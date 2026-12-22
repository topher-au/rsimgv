//! The overlay's page in the preferences. It shows a map of the item with its nine places and the elements stacked in
//! each, which can be dragged to another place or to another spot in their own. Clicking an element, or the + in a
//! place, swaps the map for the element's editor: tabs for each group of options, and Save and Cancel under them. The
//! changes to the element are kept apart until it is saved.

use crate::settings::{ChangedHandler, Settings};

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use super::media_overlay::{layout_from_settings, set_preview, Preview};
use crate::overlay::template::Template;
use crate::overlay::{
    sample, CountdownShape, Element, FilenameDisplay, FilenameWrap, IconStyle, Items, Kind, Layout, Overflow, Slot, Visibility, BAR_WIDTH_RANGE, FADE_RANGE, FILENAME_CHARS_RANGE, MIN_SIZE_RANGE, TEXT_ROTATION_RANGE, FONT_SIZE_RANGE, MARGIN_RANGE, SHADOW_BLUR_RANGE, SHADOW_OFFSET_RANGE, STROKE_RANGE, MAX_NOTIFICATIONS_RANGE, PADDING_RANGE, PROPERTIES, RADIUS_RANGE,
    SECONDS_RANGE, RING_SIZE_RANGE, RING_WIDTH_RANGE, STATUS_PARTS, RotationFormat, SpeedFormat, TextPosition, ChildAlign, Justify, SPACING_RANGE,
};

/// The element being edited, and where it goes back to.
struct Draft {
    /// Its index in the layout, or `None` for an element that is new.
    index: Option<usize>,
    element: Element,
}

pub(crate) struct Editor {
    settings: Settings,
    layout: RefCell<Layout>,
    draft: RefCell<Option<Draft>>,
    /// Holds the map and the element's editor, one at a time.
    pages: gtk::Stack,
    map: gtk::Grid,
    /// The element's editor: its tabs, and the switcher for them.
    editor_view: adw::ToolbarView,
    switcher: adw::ViewSwitcher,
    delete: gtk::Button,
    layout_handler: RefCell<Option<ChangedHandler>>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Ok(mut handler) = self.layout_handler.try_borrow_mut() {
            if let Some(handler) = handler.take() {
                self.settings.disconnect(handler);
            }
        }
    }
}

const MAP_PAGE: &str = "map";
const EDITOR_PAGE: &str = "editor";

/// The page, to put in the preferences.
/// Builds the page and returns it with its editor. The caller must keep the `Rc<Editor>` for as long as
/// the page is shown: every closure in the page holds only a weak reference to the editor (so the page's
/// widgets cannot keep it alive in a cycle), which means nothing else keeps it alive at all.
pub fn build(settings: &Settings) -> (gtk::Widget, Rc<Editor>) {
    let editor = build_editor(settings);
    (editor.pages.clone().upcast(), editor)
}

fn build_editor(settings: &Settings) -> Rc<Editor> {
    let editor = Rc::new(Editor {
        settings: settings.clone(),
        layout: RefCell::new(layout_from_settings(settings)),
        draft: RefCell::new(None),
        pages: gtk::Stack::builder().vexpand(true).hexpand(true).build(),
        map: gtk::Grid::builder().row_homogeneous(true).column_homogeneous(true).row_spacing(6).column_spacing(6).build(),
        editor_view: adw::ToolbarView::new(),
        switcher: adw::ViewSwitcher::builder().policy(adw::ViewSwitcherPolicy::Wide).build(),
        delete: gtk::Button::with_label("Delete"),
        layout_handler: RefCell::new(None),
    });
    editor.map.add_css_class("overlay-map");
    editor.map.set_vexpand(true);
    editor.map.set_hexpand(true);

    // The map fills the page, with the reset in a bar under it.
    let map_page = adw::ToolbarView::new();
    let frame = gtk::Frame::new(None);
    frame.set_child(Some(&editor.map));
    frame.set_margin_top(12);
    frame.set_margin_start(12);
    frame.set_margin_end(12);
    frame.set_margin_bottom(12);
    map_page.set_content(Some(&frame));
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.set_margin_top(12);
    bar.set_margin_bottom(12);
    bar.set_margin_start(12);
    bar.set_margin_end(12);
    let reset = gtk::Button::with_label("Reset the overlay");
    reset.set_hexpand(true);
    reset.set_halign(gtk::Align::End);
    reset.add_css_class("destructive-action");
    reset.set_tooltip_text(Some("Goes back to the layout the older seek overlay and status bar settings make"));
    reset.connect_clicked({
        let weak = Rc::downgrade(&editor);
        move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.settings.reset("viewer.overlay-layout");
                editor.reload();
            }
        }
    });
    bar.append(&reset);
    map_page.add_bottom_bar(&bar);
    editor.pages.add_named(&map_page, Some(MAP_PAGE));

    // The element's editor: tabs on top, Save and Cancel at the bottom.
    editor.editor_view.add_top_bar(&editor.switcher);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_margin_top(6);
    buttons.set_margin_bottom(6);
    buttons.set_margin_start(12);
    buttons.set_margin_end(12);
    editor.delete.add_css_class("destructive-action");
    editor.delete.connect_clicked({
        let weak = Rc::downgrade(&editor);
        move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.delete()
            }
        }
    });
    buttons.append(&editor.delete);
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    buttons.append(&spacer);
    let cancel = gtk::Button::with_label("Cancel");
    cancel.connect_clicked({
        let weak = Rc::downgrade(&editor);
        move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.close_editor()
            }
        }
    });
    buttons.append(&cancel);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.connect_clicked({
        let weak = Rc::downgrade(&editor);
        move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.save_draft()
            }
        }
    });
    buttons.append(&save);
    editor.editor_view.add_bottom_bar(&buttons);
    editor.pages.add_named(&editor.editor_view, Some(EDITOR_PAGE));

    editor.refresh_map();

    // The preview is up only while the editor is on screen: leaving the page or closing the dialog ends it.
    editor.pages.connect_unmap(|_| set_preview(None));
    editor.pages.connect_map({
        let weak = Rc::downgrade(&editor);
        move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.publish_preview();
            }
        }
    });

    // A change to the setting from outside, such as an edit of the settings file, is shown.
    let weak = Rc::downgrade(&editor);
    let handler = settings.connect_changed("viewer.overlay-layout", move |_, _| {
        if let Some(editor) = weak.upgrade() {
            if layout_from_settings(&editor.settings) != *editor.layout.borrow() {
                editor.reload();
            }
        }
    });
    editor.layout_handler.replace(Some(handler));
    editor
}

impl Editor {
    fn reload(self: &Rc<Self>) {
        self.layout.replace(layout_from_settings(&self.settings));
        self.close_editor();
    }

    fn save(&self) {
        let _ = self.settings.set_string("viewer.overlay-layout", &self.layout.borrow().to_json());
    }

    /// Changes the element being edited with `change`. Nothing is saved until the editor is.
    fn edit(&self, change: impl FnOnce(&mut Element)) {
        if let Some(draft) = self.draft.borrow_mut().as_mut() {
            change(&mut draft.element);
        }
        self.publish_preview();
    }

    /// Shows the element being edited over the item, as it is now, with the other elements faded.
    fn publish_preview(&self) {
        set_preview(self.draft.borrow().as_ref().map(|draft| Preview { index: draft.index, element: draft.element.clone() }));
    }

    /// Opens the editor on the element at `index`.
    fn open(self: &Rc<Self>, index: usize) {
        let element = self.layout.borrow().elements.get(index).cloned();
        if let Some(element) = element {
            self.open_draft(Draft { index: Some(index), element });
        }
    }

    /// Opens the editor on a new element of `kind` in `slot`, which is added to the layout when it is saved.
    fn open_new(self: &Rc<Self>, kind: Kind, slot: Slot) {
        self.open_draft(Draft { index: None, element: Element::of_kind(kind, slot) });
    }

    fn open_draft(self: &Rc<Self>, draft: Draft) {
        let element = draft.element.clone();
        self.delete.set_visible(draft.index.is_some());
        self.draft.replace(Some(draft));

        let tabs = adw::ViewStack::new();
        tabs.add_titled_with_icon(&self.general_tab(&element), Some("general"), "General", "preferences-system-symbolic");
        match element.kind {
            Kind::Template => {
                tabs.add_titled_with_icon(&self.template_tab(&element), Some("content"), "Text", "format-text-bold-symbolic");
            }
            Kind::Status => {
                tabs.add_titled_with_icon(&self.status_tab(&element), Some("content"), "Status", "media-playback-start-symbolic");
                tabs.add_titled_with_icon(&self.filename_tab(&element), Some("filename"), "Filename", "text-x-generic-symbolic");
            }
            Kind::Volume => {
                tabs.add_titled_with_icon(&self.volume_tab(&element), Some("content"), "Volume", "audio-volume-high-symbolic");
            }
            Kind::Speed => {
                tabs.add_titled_with_icon(&self.speed_tab(&element), Some("content"), "Speed", "media-seek-forward-symbolic");
            }
            Kind::Rotation => {
                tabs.add_titled_with_icon(&self.rotation_tab(&element), Some("content"), "Rotation", "object-rotate-right-symbolic");
            }
            Kind::Zoom => {
                tabs.add_titled_with_icon(&self.zoom_tab(), Some("content"), "Zoom", "zoom-in-symbolic");
            }
            Kind::Countdown => {
                tabs.add_titled_with_icon(&self.countdown_tab(&element), Some("content"), "Countdown", "alarm-symbolic");
            }
            // The text is the history's own, so there is nothing to choose of it.
            Kind::Messages | Kind::History => {}
        }
        tabs.add_titled_with_icon(&self.look_tab(&element), Some("look"), "Look", "applications-graphics-symbolic");
        tabs.add_titled_with_icon(&self.effects_tab(&element), Some("effects"), "Effects", "display-brightness-symbolic");
        for page in tabs.pages().iter::<adw::ViewStackPage>().flatten() {
            super::preferences::tighten(&page.child());
        }
        self.switcher.set_stack(Some(&tabs));
        self.editor_view.set_content(Some(&tabs));
        self.pages.set_visible_child_name(EDITOR_PAGE);
        self.publish_preview();
    }

    /// Goes back to the map, dropping what was changed in the editor.
    fn close_editor(self: &Rc<Self>) {
        self.draft.replace(None);
        set_preview(None);
        self.refresh_map();
        self.pages.set_visible_child_name(MAP_PAGE);
    }

    fn save_draft(self: &Rc<Self>) {
        if let Some(Draft { index, element }) = self.draft.take() {
            {
                let mut layout = self.layout.borrow_mut();
                match index.filter(|&index| index < layout.elements.len()) {
                    Some(index) => layout.elements[index] = element,
                    None => layout.elements.push(element),
                }
            }
            self.save();
        }
        self.close_editor();
    }

    fn delete(self: &Rc<Self>) {
        if let Some(index) = self.draft.borrow().as_ref().and_then(|draft| draft.index) {
            let mut layout = self.layout.borrow_mut();
            if index < layout.elements.len() {
                layout.elements.remove(index);
            }
            drop(layout);
            self.save();
        }
        self.close_editor();
    }

    /// Moves the element at `from` into `slot`, in front of the element at `before` if there is one, and saves.
    fn move_element(self: &Rc<Self>, from: usize, slot: Slot, before: Option<usize>) {
        if self.layout.borrow_mut().move_element(from, slot, before) {
            self.save();
        }
        // The chip that was dragged is part of what is redrawn, so that waits until the drop is over.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(editor) = weak.upgrade() {
                editor.refresh_map();
            }
        });
    }

    /// Draws the nine places with the elements in each.
    fn refresh_map(self: &Rc<Self>) {
        while let Some(child) = self.map.first_child() {
            self.map.remove(&child);
        }
        for slot in Slot::all() {
            let cell = gtk::Box::new(gtk::Orientation::Vertical, 4);
            cell.add_css_class("overlay-map-cell");

            // The place's name, and how far from the edge of the frame what is in it sits.
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let heading = gtk::Label::new(Some(&slot.name().replace('-', " ")));
            heading.add_css_class("caption");
            heading.add_css_class("dim-label");
            heading.set_hexpand(true);
            heading.set_xalign(0.0);
            heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
            header.append(&heading);
            let margin = gtk::SpinButton::with_range(f64::from(MARGIN_RANGE.0), f64::from(MARGIN_RANGE.1), 1.0);
            margin.set_value(f64::from(self.layout.borrow().margin(slot)));
            margin.set_width_chars(3);
            margin.set_tooltip_text(Some("Space from the edge of the frame, in pixels"));
            margin.connect_value_changed({
                let weak = Rc::downgrade(self);
                move |spin| {
                    if let Some(editor) = weak.upgrade() {
                        editor.layout.borrow_mut().set_margin(slot, spin.value() as i32);
                        editor.save();
                    }
                }
            });
            header.append(&margin);
            cell.append(&header);

            // The elements stack here, and scroll when there are more than the place has room for.
            let stack = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for (index, element) in self.layout.borrow().elements.iter().enumerate().filter(|(_, element)| element.slot == slot) {
                let chip = gtk::Button::with_label(&element.name);
                chip.add_css_class("overlay-chip");
                if !element.enabled {
                    chip.add_css_class("dim-label");
                }
                chip.set_tooltip_text(Some(element.kind.title()));
                chip.connect_clicked({
                    let weak = Rc::downgrade(self);
                    move |_| {
                        if let Some(editor) = weak.upgrade() {
                            editor.open(index)
                        }
                    }
                });
                self.drag_source(&chip, index);
                self.drop_target(&chip, slot, Some(index), "drop-before");
                stack.append(&chip);
            }
            let scroller = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .min_content_height(40)
                .propagate_natural_height(false)
                .vexpand(true)
                .child(&stack)
                .build();
            cell.append(&scroller);
            let add = gtk::MenuButton::builder().icon_name("list-add-symbolic").tooltip_text("Add an element here").build();
            add.add_css_class("flat");
            let choices = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let popover = gtk::Popover::new();
            for kind in Kind::ALL {
                let choice = gtk::Button::with_label(kind.title());
                choice.add_css_class("flat");
                choice.connect_clicked({
                    let weak = Rc::downgrade(self);
                    let popover = popover.clone();
                    move |_| {
                        if let Some(editor) = weak.upgrade() {
                            popover.popdown();
                            editor.open_new(kind, slot);
                        }
                    }
                });
                choices.append(&choice);
            }
            popover.set_child(Some(&choices));
            add.set_popover(Some(&popover));
            cell.append(&add);
            self.drop_target(&cell, slot, None, "drop-hover");
            self.map.attach(&cell, i32::from(slot.column), i32::from(slot.row), 1, 1);
        }
    }

    /// Lets `chip`, the element at `index`, be dragged.
    fn drag_source(&self, chip: &gtk::Button, index: usize) {
        let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        source.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&(index as u32).to_value())));
        source.connect_drag_begin({
            let chip = chip.clone();
            move |source, _| source.set_icon(Some(&gtk::WidgetPaintable::new(Some(&chip))), 0, 0)
        });
        chip.add_controller(source);
    }

    /// Lets an element dragged from the map be dropped on `widget`, which moves it into `slot` in front of the element
    /// at `before`, or to the end of the place. `hover` is the style class that shows where it would land.
    fn drop_target(self: &Rc<Self>, widget: &impl IsA<gtk::Widget>, slot: Slot, before: Option<usize>, hover: &'static str) {
        let target = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
        target.connect_drop({
            let weak = Rc::downgrade(self);
            let widget = widget.clone().upcast::<gtk::Widget>();
            move |_, value, _, _| {
                widget.remove_css_class(hover);
                let Ok(from) = value.get::<u32>() else { return false };
                let Some(editor) = weak.upgrade() else { return false };
                editor.move_element(from as usize, slot, before);
                true
            }
        });
        target.connect_enter({
            let widget = widget.clone().upcast::<gtk::Widget>();
            move |_, _, _| {
                widget.add_css_class(hover);
                gdk::DragAction::MOVE
            }
        });
        target.connect_leave({
            let widget = widget.clone().upcast::<gtk::Widget>();
            move |_| widget.remove_css_class(hover)
        });
        widget.add_controller(target);
    }

    /// A row that shows the text the element being edited makes, for sample values, kept up to date by calling what it
    /// returns.
    fn preview_row(self: &Rc<Self>) -> (adw::ActionRow, Rc<dyn Fn()>) {
        let row = adw::ActionRow::builder().title("Preview").build();
        let label = gtk::Label::new(None);
        label.set_selectable(true);
        label.set_wrap(true);
        row.add_suffix(&label);
        let weak = Rc::downgrade(self);
        let update: Rc<dyn Fn()> = Rc::new(move || {
            let Some(editor) = weak.upgrade() else { return };
            let shown = editor.draft.borrow().as_ref().map(|draft| (draft.element.text_template(), draft.element.markup));
            let (template, markup) = shown.unwrap_or_default();
            let text = Template::parse(&template).render(&sample);
            if markup && gtk::pango::parse_markup(&text, '\0').is_ok() {
                label.set_markup(&text);
            } else {
                label.set_text(&text);
            }
        });
        update();
        (row, update)
    }

    fn general_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_title(element.kind.title());
        if element.kind == Kind::Messages {
            group.set_description(Some("Notification messages appear in this place, and look as set under Look. A message that asks for a place of its own still goes there."));
        }

        let name = adw::EntryRow::builder().title("Name").text(element.name.as_str()).build();
        name.connect_changed({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.name = row.text().to_string())
                }
            }
        });
        group.add(&name);

        let enabled = adw::SwitchRow::builder().title("Shown").active(element.enabled).build();
        enabled.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.enabled = row.is_active())
                }
            }
        });
        group.add(&enabled);
        page.add(&group);

        let behaviour = adw::PreferencesGroup::new();
        if element.kind == Kind::Messages {
            behaviour.set_title("Stack");
            self.add_stack_rows(&behaviour, element);
        } else {
            behaviour.set_title("Visibility");
            self.add_when_rows(&behaviour, element);
        }
        page.add(&behaviour);
        page
    }

    fn template_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        let template = adw::EntryRow::builder().title("Text template").text(element.template.as_str()).build();
        let (preview, update) = self.preview_row();
        let update_for_markup = update.clone();
        template.connect_changed({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    let text = row.text().to_string();
                    editor.edit(|element| element.template = text);
                    update();
                }
            }
        });
        group.add(&template);
        let markup = adw::SwitchRow::builder()
            .title("Markup")
            .subtitle("Renders the text as GTK markup, such as <b>bold</b> or <span foreground=\"red\">red</span>, after the template makes it")
            .active(element.markup)
            .build();
        let refresh = update_for_markup.clone();
        markup.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.markup = row.is_active());
                    refresh();
                }
            }
        });
        group.add(&markup);
        group.add(&preview);
        page.add(&group);
        page.add(&self.layout_group(element, None, None));

        let help = adw::PreferencesGroup::new();
        help.add(&reference());
        page.add(&help);
        page
    }

    /// A group of the rows `add_layout_rows` makes.
    fn layout_group(self: &Rc<Self>, element: &Element, spacing: Option<&str>, align: Option<&str>) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::new();
        group.set_title("Layout");
        self.add_layout_rows(&group, element, spacing, align);
        group
    }

    /// Adds to `group` the rows for how the things in an element are spaced and line up: the space between them, how they line
    /// up across the way they are stacked (each named by its title, or left out for `None`), and how lines of text line up.
    fn add_layout_rows(self: &Rc<Self>, group: &adw::PreferencesGroup, element: &Element, spacing: Option<&str>, align: Option<&str>) {
        if let Some(title) = spacing {
            let row = adw::SpinRow::with_range(f64::from(SPACING_RANGE.0), f64::from(SPACING_RANGE.1), 1.0);
            row.set_title(title);
            row.set_subtitle("In pixels");
            row.set_value(f64::from(element.spacing));
            row.connect_value_notify({
                let weak = Rc::downgrade(self);
                move |row| {
                    if let Some(editor) = weak.upgrade() {
                        editor.edit(|element| element.spacing = row.value() as i32)
                    }
                }
            });
            group.add(&row);
        }
        if let Some(title) = align {
            let titles: Vec<&str> = ChildAlign::ALL.iter().map(|align| align.title()).collect();
            let row = adw::ComboRow::builder().title(title).model(&gtk::StringList::new(&titles)).build();
            row.set_selected(ChildAlign::ALL.iter().position(|candidate| *candidate == element.child_align).unwrap_or(0) as u32);
            row.connect_selected_notify({
                let weak = Rc::downgrade(self);
                move |row| {
                    if let Some(editor) = weak.upgrade() {
                        if let Some(&align) = ChildAlign::ALL.get(row.selected() as usize) {
                            editor.edit(|element| element.child_align = align);
                        }
                    }
                }
            });
            group.add(&row);
        }
        let titles: Vec<&str> = Justify::ALL.iter().map(|justify| justify.title()).collect();
        let row = adw::ComboRow::builder().title("Text justification").subtitle("How lines of text line up with each other").model(&gtk::StringList::new(&titles)).build();
        row.set_selected(Justify::ALL.iter().position(|candidate| *candidate == element.justify).unwrap_or(0) as u32);
        row.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&justify) = Justify::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.justify = justify);
                    }
                }
            }
        });
        group.add(&row);
    }

    /// The groups for a display with a bar and text: each can be turned off, the bar can stand upright, and the text sits
    /// above, below or beside the bar.
    fn bar_groups(self: &Rc<Self>, element: &Element, update: Rc<dyn Fn()>) -> (adw::PreferencesGroup, adw::PreferencesGroup) {
        let bar = adw::SwitchRow::builder().title(if element.kind == Kind::Countdown { "Show the graphic" } else { "Show the bar" }).active(element.bar).build();
        let upright = adw::ComboRow::builder().title("Bar direction").model(&gtk::StringList::new(&["Horizontal", "Vertical"])).build();
        upright.set_selected(u32::from(element.bar_vertical));
        let length = adw::SpinRow::with_range(f64::from(BAR_WIDTH_RANGE.0), f64::from(BAR_WIDTH_RANGE.1), 10.0);
        length.set_title("Bar length");
        length.set_subtitle("In pixels");
        length.set_value(f64::from(element.bar_width));
        let text = adw::SwitchRow::builder().title("Show the text").active(element.show_text).build();
        let titles: Vec<&str> = TextPosition::ALL.iter().map(|position| position.title()).collect();
        let position = adw::ComboRow::builder().title("Text position").model(&gtk::StringList::new(&titles)).build();
        position.set_selected(TextPosition::ALL.iter().position(|candidate| *candidate == element.text_position).unwrap_or(0) as u32);

        // The bar's options mean nothing without the bar, and the text's place nothing without both.
        let sensitivity: Rc<dyn Fn(bool, bool)> = Rc::new({
            let (upright, length, position) = (upright.clone(), length.clone(), position.clone());
            move |bar, text| {
                upright.set_sensitive(bar);
                length.set_sensitive(bar);
                position.set_sensitive(bar && text);
            }
        });
        sensitivity(element.bar, element.show_text);

        bar.connect_active_notify({
            let weak = Rc::downgrade(self);
            let (sensitivity, update) = (sensitivity.clone(), update.clone());
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.bar = row.is_active());
                    let show_text = editor.draft.borrow().as_ref().is_some_and(|draft| draft.element.show_text);
                    sensitivity(row.is_active(), show_text);
                    update();
                }
            }
        });
        text.connect_active_notify({
            let weak = Rc::downgrade(self);
            let (sensitivity, update) = (sensitivity.clone(), update.clone());
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.show_text = row.is_active());
                    let has_bar = editor.draft.borrow().as_ref().is_some_and(|draft| draft.element.bar);
                    sensitivity(has_bar, row.is_active());
                    update();
                }
            }
        });
        upright.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.bar_vertical = row.selected() == 1)
                }
            }
        });
        length.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.bar_width = row.value() as i32)
                }
            }
        });
        position.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&position) = TextPosition::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.text_position = position);
                    }
                }
            }
        });
        let bar_group = adw::PreferencesGroup::new();
        bar_group.set_title("Bar");
        bar_group.add(&bar);
        bar_group.add(&upright);
        bar_group.add(&length);
        let text_group = adw::PreferencesGroup::new();
        text_group.set_title("Text");
        text_group.add(&text);
        text_group.add(&position);
        (bar_group, text_group)
    }

    /// The layout of a display with a bar and text.
    fn bar_layout_group(self: &Rc<Self>, element: &Element) -> adw::PreferencesGroup {
        self.layout_group(element, Some("Space between bar and text"), Some("Bar and text alignment"))
    }

    /// The options of a slideshow countdown: a bar or a circle that empties, or fills, as the picture waits, and the time as text.
    fn countdown_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let (preview, update) = self.preview_row();
        page.add(&intro_group("The time left before the slideshow moves on from a picture. Turn the slideshow on with its key, and set the delay in the preferences' Navigation group.", &preview));
        let (graphic, text) = self.bar_groups(element, update.clone());
        graphic.set_title("Graphic");

        let titles: Vec<&str> = CountdownShape::ALL.iter().map(|shape| shape.title()).collect();
        let shape = adw::ComboRow::builder().title("Shape").model(&gtk::StringList::new(&titles)).build();
        shape.set_selected(CountdownShape::ALL.iter().position(|candidate| *candidate == element.countdown_shape).unwrap_or(0) as u32);
        shape.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&shape) = CountdownShape::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.countdown_shape = shape);
                    }
                }
            }
        });
        graphic.add(&shape);

        let size = adw::SpinRow::with_range(f64::from(RING_SIZE_RANGE.0), f64::from(RING_SIZE_RANGE.1), 2.0);
        size.set_title("Circle size");
        size.set_subtitle("The width of the circle, in pixels");
        size.set_value(f64::from(element.ring_size));
        size.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.ring_size = row.value() as i32)
                }
            }
        });
        graphic.add(&size);

        let thickness = adw::SpinRow::with_range(f64::from(RING_WIDTH_RANGE.0), f64::from(RING_WIDTH_RANGE.1), 1.0);
        thickness.set_title("Circle thickness");
        thickness.set_subtitle("The width of its ring, in pixels");
        thickness.set_value(f64::from(element.ring_width));
        thickness.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.ring_width = row.value() as i32)
                }
            }
        });
        graphic.add(&thickness);

        let fill = adw::SwitchRow::builder().title("Fill up").subtitle("Grows as the time passes, rather than emptying").active(element.fill_up).build();
        fill.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.fill_up = row.is_active())
                }
            }
        });
        graphic.add(&fill);

        let template = adw::EntryRow::builder().title("Text template").text(element.template.as_str()).build();
        template.connect_changed({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    let text = row.text().to_string();
                    editor.edit(|element| element.template = text);
                    update();
                }
            }
        });
        text.add(&template);
        text.add(&reference());
        page.add(&graphic);
        page.add(&text);
        page.add(&self.layout_group(element, Some("Space between graphic and text"), Some("Graphic and text alignment")));
        page
    }

    fn volume_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let (preview, update) = self.preview_row();
        page.add(&intro_group("The volume, shown for a moment after it changes. While each video's volume is remembered, a bar beside the video's shows the application volume.", &preview));
        let (bar, text) = self.bar_groups(element, update);
        page.add(&bar);
        page.add(&text);
        page.add(&self.bar_layout_group(element));
        page
    }

    fn speed_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_description(Some("The playback speed, shown for a moment after it changes."));
        let titles: Vec<&str> = SpeedFormat::ALL.iter().map(|format| format.title()).collect();
        let format = adw::ComboRow::builder().title("Written as").model(&gtk::StringList::new(&titles)).build();
        format.set_selected(SpeedFormat::ALL.iter().position(|candidate| *candidate == element.speed_format).unwrap_or(0) as u32);
        let (preview, update) = self.preview_row();
        format.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&format) = SpeedFormat::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.speed_format = format);
                        update();
                    }
                }
            }
        });
        group.add(&format);
        group.add(&preview);
        page.add(&group);
        page
    }

    fn rotation_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_description(Some("How far the picture or video is turned, shown for a moment after it changes."));
        let titles: Vec<&str> = RotationFormat::ALL.iter().map(|format| format.title()).collect();
        let format = adw::ComboRow::builder().title("Written as").model(&gtk::StringList::new(&titles)).build();
        format.set_selected(RotationFormat::ALL.iter().position(|candidate| *candidate == element.rotation_format).unwrap_or(0) as u32);
        let (preview, update) = self.preview_row();
        format.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&format) = RotationFormat::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.rotation_format = format);
                        update();
                    }
                }
            }
        });
        group.add(&format);
        group.add(&preview);
        page.add(&group);
        page
    }

    fn zoom_tab(self: &Rc<Self>) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_description(Some("The zoom level of a picture, in percent, shown for a moment after it changes."));
        let (preview, _) = self.preview_row();
        group.add(&preview);
        page.add(&group);
        page
    }

    fn status_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let (preview, update) = self.preview_row();
        page.add(&intro_group("The playback state and time, as mpv writes them on its own display.", &preview));
        let group = adw::PreferencesGroup::new();
        group.set_title("Parts");
        for (part, title) in STATUS_PARTS {
            let row = adw::SwitchRow::builder().title(*title).active(element.parts.iter().any(|shown| shown == part)).build();
            row.connect_active_notify({
                let weak = Rc::downgrade(self);
                let update = update.clone();
                move |row| {
                    if let Some(editor) = weak.upgrade() {
                        editor.edit(|element| {
                            element.parts.retain(|shown| shown != part);
                            if row.is_active() {
                                element.parts.push((*part).to_owned());
                            }
                        });
                        update();
                    }
                }
            });
            group.add(&row);
        }
        let titles: Vec<&str> = FilenameDisplay::ALL.iter().map(|display| display.title()).collect();
        let line = adw::ComboRow::builder().title("Display video title under it").model(&gtk::StringList::new(&titles)).build();
        line.set_selected(FilenameDisplay::ALL.iter().position(|candidate| *candidate == element.filename_display()).unwrap_or(0) as u32);
        line.connect_selected_notify({
            let weak = Rc::downgrade(self);
            let update = update.clone();
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(display) = FilenameDisplay::ALL.get(row.selected() as usize) {
                        editor.edit(|element| element.set_filename_display(*display));
                        update();
                    }
                }
            }
        });
        group.add(&line);
        page.add(&group);
        let icons = adw::ComboRow::builder()
            .title("State icons")
            .subtitle("How playing, paused and skipping are drawn")
            .model(&gtk::StringList::new(&["Emoji ▶️ ⏸️", "Characters ▶ ⏸"]))
            .build();
        icons.set_selected(u32::from(element.icon_style == IconStyle::Characters));
        icons.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.icon_style = if row.selected() == 1 { IconStyle::Characters } else { IconStyle::Emoji })
                }
            }
        });
        let layout = adw::PreferencesGroup::new();
        layout.set_title("Icons and layout");
        layout.add(&icons);
        self.add_layout_rows(&layout, element, Some("Space after the icon"), Some("Icon alignment"));
        page.add(&layout);
        page
    }

    /// The options of the filename line of a media status: its text, how it fits the room, and its own look.
    fn filename_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_title("Text");
        group.set_description(Some("The line under the status. Turn it on with Display video title under it, on the Status tab."));

        let template = adw::EntryRow::builder().title("Filename template").text(element.filename_template.as_str()).build();
        template.connect_changed({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.filename_template = row.text().to_string())
                }
            }
        });
        group.add(&template);

        let titles: Vec<&str> = FilenameWrap::ALL.iter().map(|wrap| wrap.title()).collect();
        let wrap = adw::ComboRow::builder().title("When it is long").model(&gtk::StringList::new(&titles)).build();
        wrap.set_selected(FilenameWrap::ALL.iter().position(|candidate| *candidate == element.filename_wrap).unwrap_or(0) as u32);
        let chars = adw::SpinRow::with_range(f64::from(FILENAME_CHARS_RANGE.0), f64::from(FILENAME_CHARS_RANGE.1), 1.0);
        chars.set_title("Longest line");
        chars.set_subtitle("In characters, before it wraps or is shortened");
        chars.set_value(f64::from(element.filename_chars));
        chars.set_sensitive(element.filename_wrap != FilenameWrap::SingleLine);
        wrap.connect_selected_notify({
            let weak = Rc::downgrade(self);
            let chars = chars.clone();
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    if let Some(&wrap) = FilenameWrap::ALL.get(row.selected() as usize) {
                        chars.set_sensitive(wrap != FilenameWrap::SingleLine);
                        editor.edit(|element| element.filename_wrap = wrap);
                    }
                }
            }
        });
        chars.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.filename_chars = row.value() as i32)
                }
            }
        });
        group.add(&wrap);
        group.add(&chars);
        page.add(&group);

        let look = adw::PreferencesGroup::new();
        look.set_title("Look");
        let size = adw::SpinRow::with_range(0.0, FONT_SIZE_RANGE.1, 1.0);
        size.set_title("Font size");
        size.set_subtitle("In points, or 0 for a little smaller than the text above");
        size.set_value(element.filename_font_size);
        size.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.filename_font_size = row.value())
                }
            }
        });
        look.add(&size);

        // A colour of its own, or the text's.
        let own = adw::SwitchRow::builder().title("Colour of its own").active(!element.filename_color.is_empty()).build();
        let color = self.color_row("Filename colour", if element.filename_color.is_empty() { &element.style.text_color } else { &element.filename_color }, |element, color| element.filename_color = color);
        color.set_sensitive(own.is_active());
        own.connect_active_notify({
            let weak = Rc::downgrade(self);
            let color = color.clone();
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    color.set_sensitive(row.is_active());
                    editor.edit(|element| {
                        element.filename_color = if row.is_active() { element.style.text_color.clone() } else { String::new() };
                    });
                }
            }
        });
        look.add(&own);
        look.add(&color);

        let opacity = adw::SpinRow::with_range(0.0, 100.0, 5.0);
        opacity.set_title("Opacity");
        opacity.set_subtitle("In percent");
        opacity.set_value((element.filename_opacity * 100.0).round());
        opacity.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.filename_opacity = row.value() / 100.0)
                }
            }
        });
        look.add(&opacity);
        page.add(&look);
        page
    }

    /// Adds to `group` the rows for how many notifications stack up, and what happens when the stack is full.
    fn add_stack_rows(self: &Rc<Self>, group: &adw::PreferencesGroup, element: &Element) {
        let most = adw::SpinRow::with_range(f64::from(MAX_NOTIFICATIONS_RANGE.0), f64::from(MAX_NOTIFICATIONS_RANGE.1), 1.0);
        most.set_title("Most shown at once");
        most.set_subtitle("Notifications stack up, the newest nearest the edge, to this many");
        most.set_value(f64::from(element.max_notifications));
        most.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.max_notifications = row.value() as i32)
                }
            }
        });
        group.add(&most);

        let overflow = adw::ComboRow::builder()
            .title("When the stack is full")
            .model(&gtk::StringList::new(&["Push out the oldest", "Wait for room"]))
            .build();
        overflow.set_selected(u32::from(element.overflow == Overflow::Wait));
        overflow.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.overflow = if row.selected() == 1 { Overflow::Wait } else { Overflow::PushOut })
                }
            }
        });
        group.add(&overflow);
    }

    /// Adds to `group` the rows for when the element is up, and over what.
    fn add_when_rows(self: &Rc<Self>, group: &adw::PreferencesGroup, element: &Element) {
        let visibility = adw::ComboRow::builder()
            .title("Show")
            .model(&gtk::StringList::new(&["Always", if element.kind.is_display() { "After it changes" } else { "After skipping" }, "While paused"]))
            .build();
        visibility.set_selected(match element.visibility {
            Visibility::Always => 0,
            Visibility::Seek => 1,
            Visibility::Paused => 2,
        });
        let seconds = adw::SpinRow::with_range(SECONDS_RANGE.0, SECONDS_RANGE.1, 0.5);
        seconds.set_title("Time shown");
        seconds.set_subtitle("How long it stays up after a change, in seconds");
        seconds.set_digits(1);
        seconds.set_value(element.seconds);
        seconds.set_sensitive(element.visibility == Visibility::Seek);
        visibility.connect_selected_notify({
            let weak = Rc::downgrade(self);
            let seconds = seconds.clone();
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    let visibility = match row.selected() {
                        1 => Visibility::Seek,
                        2 => Visibility::Paused,
                        _ => Visibility::Always,
                    };
                    seconds.set_sensitive(visibility == Visibility::Seek);
                    editor.edit(|element| element.visibility = visibility);
                }
            }
        });
        seconds.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.seconds = row.value())
                }
            }
        });
        // A countdown is up while the slideshow waits, whatever else is asked.
        if element.kind != Kind::Countdown {
            group.add(&visibility);
            group.add(&seconds);
        }

        let items = adw::ComboRow::builder().title("Show over").model(&gtk::StringList::new(&["Pictures and videos", "Videos", "Pictures"])).build();
        items.set_selected(match element.items {
            Items::All => 0,
            Items::Videos => 1,
            Items::Pictures => 2,
        });
        items.connect_selected_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    let items = match row.selected() {
                        1 => Items::Videos,
                        2 => Items::Pictures,
                        _ => Items::All,
                    };
                    editor.edit(|element| element.items = items);
                }
            }
        });
        group.add(&items);

        let fullscreen = adw::SwitchRow::builder().title("Only in fullscreen").active(element.fullscreen_only).build();
        fullscreen.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.fullscreen_only = row.is_active())
                }
            }
        });
        group.add(&fullscreen);
    }

    /// The text, the background behind it, and the element as a whole.
    fn look_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let style = &element.style;
        let page = adw::PreferencesPage::new();
        let text = adw::PreferencesGroup::new();
        text.set_title("Text");
        let boxed = adw::PreferencesGroup::new();
        boxed.set_title("Background");
        let whole = adw::PreferencesGroup::new();
        whole.set_title("Element");

        let family = adw::ActionRow::builder().title("Font").subtitle("The family of the font").build();
        let font = gtk::FontDialogButton::new(Some(gtk::FontDialog::new()));
        font.set_level(gtk::FontLevel::Family);
        font.set_valign(gtk::Align::Center);
        if !style.font_family.is_empty() {
            font.set_font_desc(&gtk::pango::FontDescription::from_string(&style.font_family));
        }
        font.connect_font_desc_notify({
            let weak = Rc::downgrade(self);
            move |button| {
                if let Some(editor) = weak.upgrade() {
                    let family = button.font_desc().and_then(|desc| desc.family()).map(|family| family.to_string()).unwrap_or_default();
                    editor.edit(|element| element.style.font_family = family);
                }
            }
        });
        family.add_suffix(&font);
        text.add(&family);
        let font_size = spin("Text size", "The size of the font, in points", FONT_SIZE_RANGE, 1.0, style.font_size);
        font_size.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.font_size = row.value())
                }
            }
        });
        text.add(&font_size);
        text.add(&self.color_row("Text colour", &style.text_color, |element, color| element.style.text_color = color));
        let text_opacity = percent("Text opacity", "In percent", style.text_opacity);
        text_opacity.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.text_opacity = row.value() / 100.0)
                }
            }
        });
        text.add(&text_opacity);
        let rotation = spin("Text rotation", "In degrees clockwise. Turned text is one line", TEXT_ROTATION_RANGE, 5.0, element.text_rotation);
        rotation.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.text_rotation = row.value())
                }
            }
        });
        text.add(&rotation);

        let background_on = adw::SwitchRow::builder().title("Show a background").active(style.background_on).build();
        boxed.add(&background_on);
        let background_color = self.color_row("Background colour", &style.background, |element, color| element.style.background = color);
        boxed.add(&background_color);
        let background_opacity = percent("Background opacity", "In percent", style.background_opacity);
        background_opacity.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.background_opacity = row.value() / 100.0)
                }
            }
        });
        boxed.add(&background_opacity);
        let background_rows = [background_color.upcast::<gtk::Widget>(), background_opacity.clone().upcast()];
        for row in &background_rows {
            row.set_sensitive(style.background_on);
        }
        background_on.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    for widget in &background_rows {
                        widget.set_sensitive(row.is_active());
                    }
                    editor.edit(|element| element.style.background_on = row.is_active());
                }
            }
        });
        let radius = spin("Corner radius", "In pixels", (f64::from(RADIUS_RANGE.0), f64::from(RADIUS_RANGE.1)), 1.0, f64::from(style.radius));
        radius.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.radius = row.value() as i32)
                }
            }
        });
        boxed.add(&radius);
        let padding = spin("Padding", "In pixels", (f64::from(PADDING_RANGE.0), f64::from(PADDING_RANGE.1)), 1.0, f64::from(style.padding));
        padding.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.padding = row.value() as i32)
                }
            }
        });
        boxed.add(&padding);

        let opacity = spin("Opacity", "Of the whole element, in percent", (10.0, 100.0), 5.0, style.opacity * 100.0);
        opacity.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.opacity = row.value() / 100.0)
                }
            }
        });
        whole.add(&opacity);
        let size_range = (f64::from(MIN_SIZE_RANGE.0), f64::from(MIN_SIZE_RANGE.1));
        let min_width = spin("Minimum width", "In pixels; 0 for as wide as it needs", size_range, 10.0, f64::from(style.min_width));
        min_width.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.min_width = row.value() as i32)
                }
            }
        });
        whole.add(&min_width);
        let min_height = spin("Minimum height", "In pixels; 0 for as tall as it needs", size_range, 10.0, f64::from(style.min_height));
        min_height.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.min_height = row.value() as i32)
                }
            }
        });
        whole.add(&min_height);

        page.add(&text);
        page.add(&boxed);
        page.add(&whole);
        page
    }

    /// The outline round the letters, the shadows under the text and the background, and the fade in and out.
    fn effects_tab(self: &Rc<Self>, element: &Element) -> adw::PreferencesPage {
        let style = &element.style;
        let page = adw::PreferencesPage::new();
        let outline = adw::PreferencesGroup::new();
        outline.set_title("Stroke");
        let stroke_on = adw::SwitchRow::builder().title("Stroke").subtitle("An outline round the letters").active(style.stroke_on).build();
        outline.add(&stroke_on);
        let stroke = spin("Stroke width", "In pixels", STROKE_RANGE, 0.5, style.stroke_width);
        stroke.set_digits(1);
        stroke.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.stroke_width = row.value())
                }
            }
        });
        outline.add(&stroke);
        let stroke_color = self.color_row("Stroke colour", &style.stroke_color, |element, color| element.style.stroke_color = color);
        outline.add(&stroke_color);
        let stroke_rows = [stroke.clone().upcast::<gtk::Widget>(), stroke_color.upcast()];
        for row in &stroke_rows {
            row.set_sensitive(style.stroke_on);
        }
        stroke_on.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    for widget in &stroke_rows {
                        widget.set_sensitive(row.is_active());
                    }
                    editor.edit(|element| element.style.stroke_on = row.is_active());
                }
            }
        });
        let shadow = adw::PreferencesGroup::new();
        shadow.set_title("Shadow");
        let shadow_on = adw::SwitchRow::builder().title("Shadow").subtitle("A drop shadow under the text and the background").active(style.shadow_on).build();
        shadow.add(&shadow_on);

        let text_shadow = adw::SwitchRow::builder().title("Shadow under the text").active(style.text_shadow).build();
        text_shadow.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.text_shadow = row.is_active())
                }
            }
        });
        shadow.add(&text_shadow);
        let box_shadow = adw::SwitchRow::builder().title("Shadow under the background").active(style.box_shadow).build();
        box_shadow.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.box_shadow = row.is_active())
                }
            }
        });
        shadow.add(&box_shadow);
        let shadow_x = spin("Shadow across", "How far right it falls, in pixels", SHADOW_OFFSET_RANGE, 1.0, style.shadow_x);
        shadow_x.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.shadow_x = row.value())
                }
            }
        });
        shadow.add(&shadow_x);
        let shadow_y = spin("Shadow down", "How far down it falls, in pixels", SHADOW_OFFSET_RANGE, 1.0, style.shadow_y);
        shadow_y.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.shadow_y = row.value())
                }
            }
        });
        shadow.add(&shadow_y);
        let shadow_blur = spin("Shadow blur", "In pixels", SHADOW_BLUR_RANGE, 1.0, style.shadow_blur);
        shadow_blur.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.shadow_blur = row.value())
                }
            }
        });
        shadow.add(&shadow_blur);
        let shadow_color = self.color_row("Shadow colour", &style.shadow_color, |element, color| element.style.shadow_color = color);
        shadow.add(&shadow_color);
        let shadow_opacity = percent("Shadow opacity", "In percent", style.shadow_opacity);
        shadow_opacity.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.style.shadow_opacity = row.value() / 100.0)
                }
            }
        });
        shadow.add(&shadow_opacity);
        let shadow_rows = [
            text_shadow.clone().upcast::<gtk::Widget>(),
            box_shadow.clone().upcast(),
            shadow_x.clone().upcast(),
            shadow_y.clone().upcast(),
            shadow_blur.clone().upcast(),
            shadow_color.upcast(),
            shadow_opacity.clone().upcast(),
        ];
        for row in &shadow_rows {
            row.set_sensitive(style.shadow_on);
        }
        shadow_on.connect_active_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    for widget in &shadow_rows {
                        widget.set_sensitive(row.is_active());
                    }
                    editor.edit(|element| element.style.shadow_on = row.is_active());
                }
            }
        });

        page.add(&outline);
        page.add(&shadow);
        let fading = adw::PreferencesGroup::new();
        fading.set_title("Fade");
        let fade = adw::SwitchRow::builder().title("Fade in and out").subtitle("Otherwise it appears and goes at once").active(element.fade).build();
        let fade_time = spin("Fade time", "In milliseconds", (f64::from(FADE_RANGE.0), f64::from(FADE_RANGE.1)), 50.0, f64::from(element.fade_ms));
        fade_time.set_sensitive(element.fade);
        fade.connect_active_notify({
            let weak = Rc::downgrade(self);
            let fade_time = fade_time.clone();
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    fade_time.set_sensitive(row.is_active());
                    editor.edit(|element| element.fade = row.is_active());
                }
            }
        });
        fade_time.connect_value_notify({
            let weak = Rc::downgrade(self);
            move |row| {
                if let Some(editor) = weak.upgrade() {
                    editor.edit(|element| element.fade_ms = row.value() as i32)
                }
            }
        });
        fading.add(&fade);
        fading.add(&fade_time);
        page.add(&fading);
        page
    }

    /// A row with a button that picks a colour, and calls `set` with the colour picked.
    fn color_row(self: &Rc<Self>, title: &str, current: &str, set: fn(&mut Element, String)) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title(title).build();
        let button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::builder().with_alpha(false).build()));
        button.set_valign(gtk::Align::Center);
        button.set_rgba(&gdk::RGBA::parse(current).unwrap_or(gdk::RGBA::BLACK));
        button.connect_rgba_notify({
            let weak = Rc::downgrade(self);
            move |button| {
                if let Some(editor) = weak.upgrade() {
                    let color = button.rgba().to_str().to_string();
                    editor.edit(|element| set(element, color));
                }
            }
        });
        row.add_suffix(&button);
        row
    }
}

/// A number row.
fn spin(title: &str, subtitle: &str, range: (f64, f64), step: f64, value: f64) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(range.0, range.1, step);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_value(value);
    row
}

/// A number row for a share from 0 to 1, shown in percent.
fn percent(title: &str, subtitle: &str, value: f64) -> adw::SpinRow {
    spin(title, subtitle, (0.0, 100.0), 5.0, (value * 100.0).round())
}

/// The group at the top of an element's own tab: what the element is, and a preview of the text it makes.
fn intro_group(description: &str, preview: &adw::ActionRow) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_description(Some(description));
    group.add(preview);
    group
}

/// A row that lists the properties a template can read and how to write them.
fn reference() -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder().title("Template help").subtitle("Properties and syntax").build();
    for (name, about) in PROPERTIES {
        let property = adw::ActionRow::builder().title(format!("${{{name}}}")).subtitle(*about).subtitle_selectable(true).build();
        property.set_title_selectable(true);
        row.add_row(&property);
    }
    let syntax = [
        ("${name:text}", "text while the property has no value"),
        ("${?name:text}", "text only while the property has a value"),
        ("${!name:text}", "text only while the property has no value"),
        ("${?name==value:text}", "text only while the property equals value"),
        ("${?name!=value:text}", "text only while the property is not value"),
        ("$$", "a dollar sign"),
    ];
    for (code, about) in syntax {
        row.add_row(&adw::ActionRow::builder().title(code).subtitle(about).build());
    }
    row
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Each kind of element has the tabs for its options.
    pub(crate) fn run_scenarios() {
        let editor = build_editor(&crate::settings::app_settings());
        let slot = Slot::all().next().expect("a place");
        for kind in Kind::ALL {
            editor.open_new(kind, slot);
            let tabs = editor.editor_view.content().and_downcast::<adw::ViewStack>().expect("the editor shows tabs");
            for name in ["general", "look", "effects"] {
                assert!(tabs.child_by_name(name).is_some(), "{kind:?} has {name}");
            }
            assert_eq!(tabs.child_by_name("content").is_some(), !matches!(kind, Kind::Messages | Kind::History), "{kind:?}'s own tab");
            assert_eq!(tabs.child_by_name("filename").is_some(), kind == Kind::Status, "{kind:?}'s filename tab");
            editor.close_editor();
        }
    }

    /// The samples cover every property the page lists.
    #[test]
    fn every_listed_property_has_a_sample_but_mute() {
        for (name, _) in PROPERTIES {
            assert!(sample(name).is_some() || matches!(*name, "mute" | "no-audio" | "loading" | "mirrored"), "{name} has no sample");
        }
    }
}
