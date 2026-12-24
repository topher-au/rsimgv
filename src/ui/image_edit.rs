//! The resize dialog for the image editor: by percentage or by absolute width and height, keeping the picture's
//! aspect ratio or not, from a common size, fitted to the desktop (optionally enlarging a small picture), with a
//! choice of resampling filter. The actual resampling happens in the viewer's edit session.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;

use crate::media::resample::ResizeFilter;

/// The largest width or height a resize may ask for, so a mistyped size cannot try to allocate the world.
const MAX_DIMENSION: i32 = 32768;

/// The common sizes the presets pick from, after the custom entry.
const COMMON_SIZES: &[(&str, i32, i32)] = &[
    ("640 × 480 (VGA)", 640, 480),
    ("800 × 600 (SVGA)", 800, 600),
    ("1024 × 768 (XGA)", 1024, 768),
    ("1280 × 720 (HD 720p)", 1280, 720),
    ("1920 × 1080 (Full HD)", 1920, 1080),
    ("2560 × 1440 (QHD)", 2560, 1440),
    ("3840 × 2160 (4K UHD)", 3840, 2160),
    ("1080 × 1920 (Full HD portrait)", 1080, 1920),
    ("1080 × 1080 (Square)", 1080, 1080),
    ("1200 × 630 (Social)", 1200, 630),
];

const FILTERS: [ResizeFilter; 4] = [ResizeFilter::Nearest, ResizeFilter::Bilinear, ResizeFilter::Bicubic, ResizeFilter::Lanczos];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Percentage,
    Absolute,
}

struct State {
    width: i32,
    height: i32,
    percent: f64,
    mode: Mode,
    keep_aspect: bool,
    filter: ResizeFilter,
    expand: bool,
}

struct Dialog {
    source: (i32, i32),
    state: RefCell<State>,
    syncing: Cell<bool>,
    percent_row: adw::ActionRow,
    percent_spin: gtk::SpinButton,
    width_row: adw::ActionRow,
    width_spin: gtk::SpinButton,
    height_row: adw::ActionRow,
    height_spin: gtk::SpinButton,
    keep_row: adw::SwitchRow,
    result_row: adw::ActionRow,
    size_row: adw::ComboRow,
    expand_row: adw::SwitchRow,
    filter_row: adw::ComboRow,
    apply_button: gtk::Button,
}

/// Shows the resize dialog over `parent` for a `source` picture. `on_apply` takes the width and height to resize
/// the picture to, and the filter to resample it with.
pub fn present_resize_dialog(
    parent: &impl IsA<gtk::Widget>,
    source: (i32, i32),
    on_apply: impl Fn(i32, i32, ResizeFilter) + 'static,
) {
    let source = (source.0.max(1), source.1.max(1));
    let mode_model = gtk::StringList::new(&["Percentage", "Absolute size"]);

    let percent_spin = spin_button(1.0, 1000.0, 1.0, 1, "%");
    let width_spin = spin_button(1.0, f64::from(MAX_DIMENSION), 1.0, 0, "px");
    let height_spin = spin_button(1.0, f64::from(MAX_DIMENSION), 1.0, 0, "px");
    width_spin.set_value(f64::from(source.0));
    height_spin.set_value(f64::from(source.1));

    let percent_row = action_row("Percentage", "The share of the original width and height");
    percent_row.add_suffix(&percent_spin);
    let width_row = action_row("Width", "The new width in pixels");
    width_row.add_suffix(&width_spin);
    let height_row = action_row("Height", "The new height in pixels");
    height_row.add_suffix(&height_spin);

    let mode_row = adw::ComboRow::builder().title("Resize by").selected(0).build();
    mode_row.set_model(Some(&mode_model));
    let keep_row = adw::SwitchRow::builder()
        .title("Keep aspect ratio")
        .subtitle("Change the height with the width, and the other way round")
        .active(true)
        .build();
    let result_row = adw::ActionRow::builder().title("New size").selectable(false).build();

    let mut preset_items: Vec<&str> = vec!["Custom"];
    preset_items.extend(COMMON_SIZES.iter().map(|(label, _, _)| *label));
    let preset_model = gtk::StringList::new(&preset_items);
    let size_row = adw::ComboRow::builder().title("Common sizes").selected(0).build();
    size_row.set_model(Some(&preset_model));

    let desktop_row = adw::ActionRow::builder()
        .title("Fit to desktop")
        .subtitle("Scale the picture to fit within the desktop")
        .build();
    let fit_button = gtk::Button::with_label("Fit to Desktop");
    fit_button.set_valign(gtk::Align::Center);
    desktop_row.add_suffix(&fit_button);
    let expand_row = adw::SwitchRow::builder()
        .title("Expand smaller images")
        .subtitle("When fitting to the desktop, enlarge a picture that is smaller than it")
        .build();

    let filter_labels: Vec<&str> = FILTERS.iter().map(|filter| filter.label()).collect();
    let filter_model = gtk::StringList::new(&filter_labels);
    let filter_row = adw::ComboRow::builder().title("Resize filter").selected(2).build();
    filter_row.set_model(Some(&filter_model));

    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::with_label("Resize");
    apply.add_css_class("suggested-action");
    apply.set_sensitive(false);

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Resize Image", &format!("{} × {} pixels", source.0, source.1))));
    header.pack_start(&cancel);
    header.pack_end(&apply);

    let size_group = adw::PreferencesGroup::builder().title("Size").build();
    size_group.add(&mode_row);
    size_group.add(&percent_row);
    size_group.add(&width_row);
    size_group.add(&height_row);
    size_group.add(&keep_row);
    size_group.add(&result_row);
    let preset_group = adw::PreferencesGroup::builder().title("Presets").build();
    preset_group.add(&size_row);
    preset_group.add(&desktop_row);
    preset_group.add(&expand_row);
    let quality_group = adw::PreferencesGroup::builder().title("Quality").build();
    quality_group.add(&filter_row);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.set_margin_start(12);
    page.set_margin_end(12);
    page.set_margin_top(8);
    page.set_margin_bottom(8);
    page.append(&size_group);
    page.append(&preset_group);
    page.append(&quality_group);

    let scrolled = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&page).vexpand(true).build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scrolled));
    let dialog = adw::Dialog::builder().content_width(520).content_height(580).child(&toolbar).build();

    let state = Rc::new(Dialog {
        source,
        state: RefCell::new(State {
            width: source.0,
            height: source.1,
            percent: 100.0,
            mode: Mode::Percentage,
            keep_aspect: true,
            filter: ResizeFilter::Bicubic,
            expand: false,
        }),
        syncing: Cell::new(false),
        percent_row: percent_row.clone(),
        percent_spin: percent_spin.clone(),
        width_row: width_row.clone(),
        width_spin: width_spin.clone(),
        height_row: height_row.clone(),
        height_spin: height_spin.clone(),
        keep_row: keep_row.clone(),
        result_row: result_row.clone(),
        size_row: size_row.clone(),
        expand_row: expand_row.clone(),
        filter_row: filter_row.clone(),
        apply_button: apply.clone(),
    });
    state.refresh();

    mode_row.connect_selected_notify({
        let state = Rc::downgrade(&state);
        move |row| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_mode_changed(row.selected());
        }
    });
    percent_spin.connect_value_changed({
        let state = Rc::downgrade(&state);
        move |spin| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_percent_changed(spin.value());
        }
    });
    width_spin.connect_value_changed({
        let state = Rc::downgrade(&state);
        move |spin| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_width_changed(spin.value());
        }
    });
    height_spin.connect_value_changed({
        let state = Rc::downgrade(&state);
        move |spin| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_height_changed(spin.value());
        }
    });
    keep_row.connect_active_notify({
        let state = Rc::downgrade(&state);
        move |row| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_keep_aspect_changed(row.is_active());
        }
    });
    size_row.connect_selected_notify({
        let state = Rc::downgrade(&state);
        move |row| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.on_preset_selected(row.selected() as usize);
        }
    });
    fit_button.connect_clicked({
        let state = Rc::downgrade(&state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.fit_to_desktop();
            }
        }
    });
    expand_row.connect_active_notify({
        let state = Rc::downgrade(&state);
        move |row| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            state.state.borrow_mut().expand = row.is_active();
        }
    });
    filter_row.connect_selected_notify({
        let state = Rc::downgrade(&state);
        move |row| {
            let Some(state) = state.upgrade() else { return };
            if state.syncing.get() {
                return;
            }
            let index = (row.selected() as usize).min(FILTERS.len() - 1);
            state.state.borrow_mut().filter = FILTERS[index];
        }
    });

    cancel.connect_clicked({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    apply.connect_clicked({
        let dialog = dialog.clone();
        let state = Rc::downgrade(&state);
        let on_apply = Rc::new(on_apply);
        move |_| {
            let Some(state) = state.upgrade() else { return };
            let (width, height, filter) = {
                let state = state.state.borrow();
                (state.width, state.height, state.filter)
            };
            if (width, height) != state.source {
                (*on_apply)(width, height, filter);
            }
            dialog.close();
        }
    });

    dialog.present(Some(parent));
}

fn spin_button(lower: f64, upper: f64, step: f64, digits: u32, unit: &str) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(lower, upper, step);
    spin.set_numeric(true);
    spin.set_digits(digits);
    spin.set_width_chars(7);
    spin.set_valign(gtk::Align::Center);
    spin.set_tooltip_text(Some(unit));
    spin
}

fn action_row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder().title(title).subtitle(subtitle).selectable(false).build()
}

impl Dialog {
    /// Brings the widgets in line with the state, and decides whether the size has changed.
    fn refresh(&self) {
        self.syncing.set(true);
        let state = self.state.borrow();
        let absolute = state.mode == Mode::Absolute;
        self.percent_row.set_visible(!absolute);
        self.width_row.set_visible(absolute);
        self.height_row.set_visible(absolute);
        self.keep_row.set_visible(absolute);
        self.percent_spin.set_value(state.percent);
        self.width_spin.set_value(f64::from(state.width));
        self.height_spin.set_value(f64::from(state.height));
        self.keep_row.set_active(state.keep_aspect);
        self.expand_row.set_active(state.expand);
        self.filter_row.set_selected(FILTERS.iter().position(|filter| *filter == state.filter).unwrap_or(2) as u32);
        self.result_row.set_subtitle(&format!("{} × {} pixels", state.width, state.height));
        let preset = COMMON_SIZES.iter().position(|(_, width, height)| *width == state.width && *height == state.height);
        self.size_row.set_selected(preset.map_or(0, |index| index as u32 + 1));
        self.apply_button.set_sensitive((state.width, state.height) != self.source);
        drop(state);
        self.syncing.set(false);
    }

    fn on_mode_changed(&self, selected: u32) {
        let mut state = self.state.borrow_mut();
        let mode = if selected == 0 { Mode::Percentage } else { Mode::Absolute };
        if state.mode == mode {
            return;
        }
        state.mode = mode;
        if mode == Mode::Percentage {
            state.percent = f64::from(state.width) / f64::from(self.source.0) * 100.0;
        } else {
            let percent = state.percent.clamp(1.0, 1000.0);
            state.width = scaled_dimension(self.source.0, percent);
            state.height = scaled_dimension(self.source.1, percent);
        }
        drop(state);
        self.refresh();
    }

    fn on_percent_changed(&self, value: f64) {
        let percent = value.clamp(1.0, 1000.0);
        let mut state = self.state.borrow_mut();
        state.percent = percent;
        state.width = scaled_dimension(self.source.0, percent);
        state.height = scaled_dimension(self.source.1, percent);
        state.keep_aspect = true;
        drop(state);
        self.refresh();
    }

    fn on_width_changed(&self, value: f64) {
        let width = (value.round() as i32).clamp(1, MAX_DIMENSION);
        let mut state = self.state.borrow_mut();
        state.width = width;
        if state.keep_aspect {
            state.height = aspect_height(self.source, width);
        }
        state.percent = f64::from(width) / f64::from(self.source.0) * 100.0;
        drop(state);
        self.refresh();
    }

    fn on_height_changed(&self, value: f64) {
        let height = (value.round() as i32).clamp(1, MAX_DIMENSION);
        let mut state = self.state.borrow_mut();
        state.height = height;
        if state.keep_aspect {
            state.width = aspect_width(self.source, height);
        }
        state.percent = f64::from(state.width) / f64::from(self.source.0) * 100.0;
        drop(state);
        self.refresh();
    }

    fn on_keep_aspect_changed(&self, active: bool) {
        let mut state = self.state.borrow_mut();
        state.keep_aspect = active;
        if active {
            state.height = aspect_height(self.source, state.width);
        }
        drop(state);
        self.refresh();
    }

    fn on_preset_selected(&self, index: usize) {
        if index == 0 {
            return;
        }
        let Some((_, width, height)) = COMMON_SIZES.get(index - 1).copied() else { return };
        let mut state = self.state.borrow_mut();
        state.mode = Mode::Absolute;
        state.width = width.clamp(1, MAX_DIMENSION);
        state.height = height.clamp(1, MAX_DIMENSION);
        let source_ratio = f64::from(self.source.0) / f64::from(self.source.1.max(1));
        let preset_ratio = f64::from(width) / f64::from(height.max(1));
        state.keep_aspect = (source_ratio - preset_ratio).abs() < 0.005;
        state.percent = f64::from(state.width) / f64::from(self.source.0) * 100.0;
        drop(state);
        self.refresh();
    }

    fn fit_to_desktop(&self) {
        let (desktop_width, desktop_height) = desktop_size();
        let mut state = self.state.borrow_mut();
        let scale = (f64::from(desktop_width) / f64::from(self.source.0))
            .min(f64::from(desktop_height) / f64::from(self.source.1))
            .min(1000.0);
        let scale = if !state.expand && scale > 1.0 { 1.0 } else { scale };
        state.mode = Mode::Absolute;
        state.keep_aspect = true;
        state.width = ((f64::from(self.source.0) * scale).round() as i32).clamp(1, MAX_DIMENSION);
        state.height = ((f64::from(self.source.1) * scale).round() as i32).clamp(1, MAX_DIMENSION);
        state.percent = f64::from(state.width) / f64::from(self.source.0) * 100.0;
        drop(state);
        self.refresh();
    }
}

fn scaled_dimension(source: i32, percent: f64) -> i32 {
    ((f64::from(source) * percent / 100.0).round() as i32).clamp(1, MAX_DIMENSION)
}

fn aspect_height(source: (i32, i32), width: i32) -> i32 {
    ((f64::from(width) * f64::from(source.1) / f64::from(source.0.max(1))).round() as i32).clamp(1, MAX_DIMENSION)
}

fn aspect_width(source: (i32, i32), height: i32) -> i32 {
    ((f64::from(height) * f64::from(source.0) / f64::from(source.1.max(1))).round() as i32).clamp(1, MAX_DIMENSION)
}

/// The desktop's pixel size, from the first monitor, or a common 1920 by 1080 when there is no display to ask.
fn desktop_size() -> (i32, i32) {
    let Some(display) = gdk::Display::default() else { return (1920, 1080) };
    let monitors = display.monitors();
    let Some(monitor) = monitors.item(0).and_downcast::<gdk::Monitor>() else { return (1920, 1080) };
    let geometry = monitor.geometry();
    let scale = monitor.scale_factor().max(1);
    ((geometry.width().saturating_mul(scale)).max(1), (geometry.height().saturating_mul(scale)).max(1))
}

