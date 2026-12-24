//! The control bar floating over a video: previous and next, rewind and fast forward, play and pause,
//! the playback time and duration, a position slider, and a volume button. The button toggles mute,
//! and hovering it reveals a vertical volume slider above it.

use std::cell::{Cell, OnceCell, RefCell};
use std::time::Duration;

use gtk::glib::subclass::Signal;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::glib;

use super::media_viewer::{MAX_VOLUME, VOLUME_STEP};
use crate::media::chapters::{self, Chapter};
use crate::mpv::MpvStream;
use super::media_overlay::{unique_class, Sheet};

/// Microseconds in a second, the unit that media timestamps and durations use.
const MICROS: f64 = 1_000_000.0;
/// How long the position slider is left where the user put it after a seek, so a position that has not caught up with the seek
/// does not pull it back while it is dragged.
const SEEK_HOLD: Duration = Duration::from_millis(400);
/// How close to a chapter, in pixels along the position slider, a seek with the pointer snaps to it.
const SNAP_PIXELS: f64 = 8.0;
/// How long the pointer may be off the volume button and its slider before the slider closes.
const VOLUME_HIDE_DELAY: Duration = Duration::from_millis(250);

/// The stylesheet that colours the position slider with `class` by `heat`, each part's from 0 (never watched) to 100.
fn heat_css(class: &str, heat: &[u8]) -> String {
    let count = heat.len() as f64;
    let stops: Vec<String> = heat
        .iter()
        .enumerate()
        // A part's colour is at its middle and blends into its neighbours', so the heat reads as a smooth gradient.
        .map(|(index, &heat)| format!("{} {:.3}%", heat_colour(heat), (index as f64 + 0.5) / count * 100.0))
        .collect();
    format!(
        "scale.{class} trough {{ background-image: linear-gradient(to right, {}); }}\n\
         scale.{class} trough highlight {{ background-image: none; background-color: rgba(255, 255, 255, 0.3); }}",
        stops.join(", ")
    )
}

/// The colour of a part of the video with `heat`, from 0 to 100: grey for none, green up to 30, yellow up to 65, orange up
/// to 85, and red above that.
fn heat_colour(heat: u8) -> &'static str {
    match heat {
        0 => "rgba(140, 140, 140, 0.55)",
        1..=30 => "rgb(60, 190, 80)",
        31..=65 => "rgb(240, 210, 50)",
        66..=85 => "rgb(240, 140, 40)",
        _ => "rgb(225, 55, 50)",
    }
}

/// The time shown for `micros`, as `M:SS`, or `H:MM:SS` once it is an hour or more.
pub fn format_time(micros: i64) -> String {
    let total = micros.max(0) / 1_000_000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Where a seek by `step` from `current` lands, kept within the media. While the duration is unknown
/// (zero), only the start limits the seek.
pub fn seek_target(current: i64, step: i64, duration: i64) -> i64 {
    let target = (current + step).max(0);
    if duration > 0 { target.min(duration) } else { target }
}

/// `micros` as the time it takes to watch at `speed` times normal, when `scaled`; otherwise as it is.
pub fn scaled_time(micros: i64, speed: f64, scaled: bool) -> i64 {
    if scaled && speed > 0.0 {
        (micros as f64 / speed).round() as i64
    } else {
        micros
    }
}

/// The volume button's icon for a volume level and mute state.
pub fn volume_icon(volume: f64, muted: bool) -> &'static str {
    if muted || volume <= 0.0 {
        "audio-volume-muted-symbolic"
    } else if volume < 0.34 {
        "audio-volume-low-symbolic"
    } else if volume < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

/// Gives `button` the icon and tooltip, when it does not have them, so a refresh with nothing changed leaves it alone.
fn set_button(button: &gtk::Button, icon: &str, tooltip: &str) {
    if button.icon_name().as_deref() != Some(icon) {
        button.set_icon_name(icon);
    }
    if button.tooltip_text().as_deref() != Some(tooltip) {
        button.set_tooltip_text(Some(tooltip));
    }
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/au/topher/rsimgv/ui/media_controls.ui")]
    pub struct MediaControls {
        #[template_child]
        pub previous_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub play_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub stop_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub next_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub time_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub duration_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub auto_advance_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub favourite_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub position: TemplateChild<gtk::Scale>,
        #[template_child]
        pub chapters_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub volume_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub volume_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub volume_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub volume_slider_box: TemplateChild<gtk::Box>,
        /// The vertical volume slider, which the revealer shows above the volume button while it is hovered.
        pub(super) volume_scale: OnceCell<gtk::Scale>,
        pub(super) volume_hide: RefCell<Option<glib::SourceId>>,
        /// The video being controlled, if any.
        pub(super) media: RefCell<Option<gtk::MediaStream>>,
        /// The volume and mute state. It outlives each video, so a new one starts at the same level.
        pub(super) volume: Cell<f64>,
        pub(super) muted: Cell<bool>,
        /// When the user last moved the position slider.
        pub(super) seeked_at: Cell<Option<std::time::Instant>>,
        /// The list in the chapters button's popover, and the chapters it and the slider's marks show, with the video and its
        /// length they were made for, so they are made again when either changes.
        pub(super) chapter_list: OnceCell<gtk::ListBox>,
        pub(super) chapters: RefCell<Vec<Chapter>>,
        pub(super) chapters_key: Cell<Option<(u64, i64)>>,
        pub(super) current_chapter: Cell<Option<usize>>,
        /// Whether the pointer is holding the position slider, so a seek is by the pointer and snaps to chapters.
        pub(super) pointer_down: Cell<bool>,
        /// Whether playback times are shown as the time they take at the playback speed.
        pub(super) scale_times: Cell<bool>,
        /// The class that only the position slider's watch-heat stylesheet matches, and the colours that sheet was last
        /// made from, with the sheet.
        pub(super) heat_class: OnceCell<String>,
        pub(super) heat: RefCell<(Vec<u8>, Option<Sheet>)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MediaControls {
        const NAME: &'static str = "RsimgvMediaControls";
        type Type = super::MediaControls;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MediaControls {
        fn constructed(&self) {
            self.parent_constructed();
            self.volume.set(1.0);
            let obj = self.obj();
            let weak = obj.downgrade();

            // The slider lives in the same widget tree as the volume button, rather than in a popover on its
            // own surface, so the pointer moving from the button onto the slider is not read as leaving.
            let scale = gtk::Scale::with_range(gtk::Orientation::Vertical, 0.0, MAX_VOLUME, 0.05);
            // A vertical scale runs from its top down; inverted, loud is at the top, as a volume slider should be.
            scale.set_inverted(true);
            scale.set_draw_value(false);
            scale.set_size_request(-1, 120);
            scale.set_value(1.0);
            // While muted, the knob sits at silence and the fill shows the volume that unmuting brings back.
            scale.set_restrict_to_fill_level(false);
            scale.set_fill_level(1.0);
            self.volume_slider_box.append(&scale);
            let heat_class = unique_class("position-heat");
            self.position.add_css_class(&heat_class);
            let _ = self.heat_class.set(heat_class);
            let _ = self.volume_scale.set(scale.clone());

            let hover = gtk::EventControllerMotion::new();
            hover.connect_enter({
                let weak = weak.clone();
                move |_, _, _| {
                    if let Some(controls) = weak.upgrade() {
                        controls.show_volume();
                    }
                }
            });
            hover.connect_leave({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.hide_volume_later();
                    }
                }
            });
            self.volume_overlay.add_controller(hover);

            self.previous_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.emit_by_name::<()>("previous-requested", &[]);
                    }
                }
            });
            self.next_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.emit_by_name::<()>("next-requested", &[]);
                    }
                }
            });
            self.stop_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.stop();
                    }
                }
            });
            self.auto_advance_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.emit_by_name::<()>("auto-advance-requested", &[]);
                    }
                }
            });
            self.favourite_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.emit_by_name::<()>("favourite-requested", &[]);
                    }
                }
            });
            // Scrolling over the volume button turns the volume up or down a step.
            let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            scroll.connect_scroll({
                let weak = weak.clone();
                move |_, _, dy| {
                    if let Some(controls) = weak.upgrade() {
                        controls.adjust_volume(if dy < 0.0 { VOLUME_STEP } else { -VOLUME_STEP });
                    }
                    glib::Propagation::Stop
                }
            });
            self.volume_button.add_controller(scroll);
            self.play_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.toggle_playing();
                    }
                }
            });
            self.volume_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(controls) = weak.upgrade() {
                        controls.toggle_mute();
                    }
                }
            });
            // Only the user's drags and key presses reach these handlers, not the values set in `refresh`.
            self.position.connect_change_value({
                let weak = weak.clone();
                move |scale, _, seconds| {
                    let Some(controls) = weak.upgrade() else { return glib::Propagation::Proceed };
                    let snapped = controls.snap_to_chapter(seconds);
                    controls.seek_to(snapped);
                    if snapped == seconds {
                        return glib::Propagation::Proceed;
                    }
                    scale.set_value(snapped);
                    glib::Propagation::Stop
                }
            });
            // Only a seek by the pointer snaps to a chapter; the arrow keys step by their own amount.
            let press = gtk::GestureClick::new();
            press.set_propagation_phase(gtk::PropagationPhase::Capture);
            let release = |controls: &super::MediaControls| controls.imp().pointer_down.set(false);
            press.connect_pressed({
                let weak = weak.clone();
                move |_, _, _, _| {
                    if let Some(controls) = weak.upgrade() {
                        controls.imp().pointer_down.set(true);
                    }
                }
            });
            press.connect_released({
                let weak = weak.clone();
                move |_, _, _, _| weak.upgrade().iter().for_each(release)
            });
            press.connect_stopped({
                let weak = weak.clone();
                move |_| weak.upgrade().iter().for_each(release)
            });
            press.connect_cancel({
                let weak = weak.clone();
                move |_, _| weak.upgrade().iter().for_each(release)
            });
            self.position.add_controller(press);

            // The chapters button pops up the list of chapters, which the controls fill in when a video has some.
            let list = gtk::ListBox::new();
            list.add_css_class("navigation-sidebar");
            list.set_selection_mode(gtk::SelectionMode::Single);
            list.connect_row_activated({
                let weak = weak.clone();
                move |_, row| {
                    let Some(controls) = weak.upgrade() else { return };
                    let start = controls.imp().chapters.borrow().get(row.index() as usize).map(|chapter| chapter.start);
                    if let Some(start) = start {
                        controls.seek_to(start as f64 / MICROS);
                    }
                    controls.imp().chapters_button.popdown();
                }
            });
            let scroller = gtk::ScrolledWindow::builder()
                .child(&list)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .propagate_natural_width(true)
                .max_content_height(360)
                .min_content_width(260)
                .build();
            let popover = gtk::Popover::new();
            popover.set_child(Some(&scroller));
            self.chapters_button.set_popover(Some(&popover));
            let _ = self.chapter_list.set(list);
            scale.connect_change_value({
                let weak = weak.clone();
                move |_, _, volume| {
                    if let Some(controls) = weak.upgrade() {
                        controls.set_volume_level(volume);
                    }
                    glib::Propagation::Proceed
                }
            });

            // Nothing is shown while the controls are hidden, so they catch up when they are shown.
            obj.connect_map(|controls| controls.refresh());
            obj.refresh();
        }

        fn signals() -> &'static [Signal] {
            use std::sync::LazyLock;
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| {
                vec![
                    Signal::builder("previous-requested").build(),
                    Signal::builder("next-requested").build(),
                    Signal::builder("auto-advance-requested").build(),
                    Signal::builder("favourite-requested").build(),
                    Signal::builder("audio-adjusted").build(),
                ]
            });
            SIGNALS.as_ref()
        }
    }

    impl WidgetImpl for MediaControls {}
    impl BoxImpl for MediaControls {}
}

glib::wrapper! {
    pub struct MediaControls(ObjectSubclass<imp::MediaControls>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl MediaControls {
    /// Drives `media` from these controls and shows its state. `None` clears them.
    pub fn set_media(&self, media: Option<&gtk::MediaStream>) {
        self.imp().media.replace(media.cloned());
        self.imp().chapters_key.set(None);
        if let Some(media) = media {
            // Any change to the media, such as its position or play state, updates the controls.
            let weak = self.downgrade();
            media.connect_notify_local(None, move |_, _| {
                if let Some(controls) = weak.upgrade() {
                    if controls.is_mapped() {
                        controls.refresh();
                    }
                }
            });
            self.apply_audio();
        } else {
            self.refresh();
        }
    }

    /// The video's chapters, in order; none when it has none or there is no video.
    pub fn chapters(&self) -> Vec<Chapter> {
        let media = self.imp().media.borrow();
        media.as_ref().and_then(|media| media.downcast_ref::<MpvStream>()).map(MpvStream::chapters).unwrap_or_default()
    }

    /// Calls `callback` when the auto-advance button is pressed.
    pub fn connect_auto_advance_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("auto-advance-requested", false, move |values| {
            let controls = values[0].get::<MediaControls>().expect("controls argument");
            callback(&controls);
            None
        })
    }

    /// Calls `callback` when the favourite button is pressed.
    pub fn connect_favourite_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("favourite-requested", false, move |values| {
            let controls = values[0].get::<MediaControls>().expect("controls argument");
            callback(&controls);
            None
        })
    }

    /// Calls `callback` when the user changes the volume or mute state, rather than the viewer setting it.
    pub fn connect_audio_adjusted<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("audio-adjusted", false, move |values| {
            let controls = values[0].get::<MediaControls>().expect("controls argument");
            callback(&controls);
            None
        })
    }

    /// Shows whether the viewer auto-advances, on the auto-advance button.
    pub fn set_auto_advance(&self, on: bool) {
        self.imp().auto_advance_button.set_active(on);
    }

    /// Shows whether the item shown is a favourite, on the favourite button.
    pub fn set_favourite(&self, on: bool) {
        let button = &self.imp().favourite_button;
        button.set_active(on);
        button.set_tooltip_text(Some(if on { "Remove from favourites" } else { "Add to favourites" }));
    }

    /// Colours the position slider's trough by how much each equal part of the video has been watched, from 0 (never) to
    /// 100 (the most): grey where it never was, then green, yellow, orange and red as it was watched more. The part already played
    /// is veiled in white so the heat shows through it. An empty `heat` leaves the slider as it is.
    pub fn set_heat(&self, heat: &[u8]) {
        let imp = self.imp();
        let mut held = imp.heat.borrow_mut();
        if held.0 == heat {
            return;
        }
        let class = imp.heat_class.get().map_or("", String::as_str);
        held.1 = heat.iter().any(|&heat| heat > 0).then(|| Sheet::new(&heat_css(class, heat)));
        held.0 = heat.to_vec();
    }

    /// Sets whether the time and length are shown as the time they take at the playback speed.
    pub fn set_time_scaling(&self, scaled: bool) {
        self.imp().scale_times.set(scaled);
        self.refresh();
    }

    /// Stops the video: it pauses, and goes back to its start.
    pub fn stop(&self) {
        if let Some(media) = self.imp().media.borrow().clone() {
            media.pause();
            media.seek(0);
        }
    }

    /// Enables the previous and next buttons, which are off at either end of the folder.
    pub fn set_navigation(&self, has_previous: bool, has_next: bool) {
        self.imp().previous_button.set_sensitive(has_previous);
        self.imp().next_button.set_sensitive(has_next);
    }

    /// Pauses the video, if one is playing.
    pub fn pause(&self) {
        let Some(media) = self.imp().media.borrow().clone() else { return };
        media.pause();
    }

    /// Plays the video if it is paused, and pauses it if it is playing. A video that has ended starts again.
    pub fn toggle_playing(&self) {
        let Some(media) = self.imp().media.borrow().clone() else { return };
        if media.is_playing() {
            media.pause();
        } else {
            if media.is_ended() {
                media.seek(0);
            }
            media.play();
        }
    }

    /// Whether the volume slider is open, which keeps the controls shown while it is used.
    pub fn is_volume_open(&self) -> bool {
        self.imp().volume_revealer.reveals_child()
    }

    /// Whether the chapter list is open, which keeps the controls shown while it is used.
    pub fn is_chapters_open(&self) -> bool {
        self.imp().chapters_button.popover().is_some_and(|popover| popover.is_visible())
    }

    /// Calls `callback` when the previous button is clicked.
    pub fn connect_previous_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("previous-requested", false, move |values| {
            let controls = values[0].get::<MediaControls>().expect("controls argument");
            callback(&controls);
            None
        })
    }

    /// Calls `callback` when the next button is clicked.
    pub fn connect_next_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("next-requested", false, move |values| {
            let controls = values[0].get::<MediaControls>().expect("controls argument");
            callback(&controls);
            None
        })
    }

    /// Moves the playback position by `step` microseconds from `from`, or from where the video is, within the video.
    /// Returns where it moves to, or `None` when there is no video.
    pub fn seek_by(&self, from: Option<i64>, step: i64) -> Option<i64> {
        let media = self.imp().media.borrow().clone()?;
        let target = seek_target(from.unwrap_or_else(|| media.timestamp()), step, media.duration());
        media.seek(target);
        Some(target)
    }

    /// Goes to 'micros' from the start of the video, within the video, and returns where it goes to, or
    /// 'None' when there is no video.
    pub fn seek_to_position(&self, micros: i64) -> Option<i64> {
        let media = self.imp().media.borrow().clone()?;
        let target = seek_target(0, micros, media.duration());
        media.seek(target);
        Some(target)
    }

    /// `seconds` moved onto the chapter start within reach of it, when the pointer is holding the slider.
    fn snap_to_chapter(&self, seconds: f64) -> f64 {
        let imp = self.imp();
        let width = imp.position.width();
        let upper = imp.position.adjustment().upper();
        if !imp.pointer_down.get() || width <= 0 || upper <= 0.0 {
            return seconds;
        }
        let tolerance = SNAP_PIXELS * upper / f64::from(width);
        let snapped = chapters::snap(&imp.chapters.borrow(), (seconds * MICROS) as i64, (tolerance * MICROS) as i64);
        if snapped == (seconds * MICROS) as i64 { seconds } else { snapped as f64 / MICROS }
    }

    /// Seeks to `seconds` into the video, as the position slider was dragged to.
    fn seek_to(&self, seconds: f64) {
        self.imp().seeked_at.set(Some(std::time::Instant::now()));
        if let Some(media) = self.imp().media.borrow().clone() {
            media.seek((seconds * MICROS) as i64);
        }
    }

    /// The volume, from 0 to 2 where 1 is full, and whether the video is muted.
    pub fn audio(&self) -> (f64, bool) {
        (self.imp().volume.get(), self.imp().muted.get())
    }

    /// Sets the volume and mute state, to the video shown if there is one.
    pub fn set_audio(&self, volume: f64, muted: bool) {
        let imp = self.imp();
        imp.volume.set(volume.clamp(0.0, MAX_VOLUME));
        imp.muted.set(muted);
        self.apply_audio();
    }

    /// Changes the volume by `delta`, kept between silence and the loudest. Any change unmutes.
    pub fn adjust_volume(&self, delta: f64) {
        self.set_volume_level((self.imp().volume.get() + delta).clamp(0.0, MAX_VOLUME));
    }

    /// Mutes the video, or unmutes it.
    pub fn toggle_mute(&self) {
        let imp = self.imp();
        imp.muted.set(!imp.muted.get());
        self.apply_audio();
        self.emit_by_name::<()>("audio-adjusted", &[]);
    }

    /// Sets the volume, as the slider or a key does. Unmutes.
    fn set_volume_level(&self, volume: f64) {
        let imp = self.imp();
        imp.volume.set(volume);
        imp.muted.set(false);
        self.apply_audio();
        self.emit_by_name::<()>("audio-adjusted", &[]);
    }

    /// Pushes the volume and mute state to the video.
    fn apply_audio(&self) {
        let imp = self.imp();
        if let Some(media) = imp.media.borrow().as_ref() {
            media.set_volume(imp.volume.get().min(1.0));
            // The media's own volume stops at full; the stream goes on to the boost.
            if let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() {
                stream.set_level(imp.volume.get());
            }
            media.set_muted(imp.muted.get());
        }
        self.refresh();
    }

    /// Shows the state of the video: its play button, time, position and volume. A value that is already
    /// shown is not set again, so the sliders are not moved while the user drags them.
    fn refresh(&self) {
        let imp = self.imp();
        let media = imp.media.borrow().clone();
        let (playing, position, duration, seeking) = media
            .as_ref()
            .map_or((false, 0, 0, false), |media| {
                (media.is_playing(), media.timestamp(), media.duration(), media.is_seeking())
            });

        let (icon, tooltip) = if playing { ("media-playback-pause-symbolic", "Pause") } else { ("media-playback-start-symbolic", "Play") };
        set_button(&imp.play_button, icon, tooltip);
        let speed = media
            .as_ref()
            .and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>())
            .and_then(crate::mpv::MpvStream::speed)
            .unwrap_or(1.0);
        let duration_text = format_time(scaled_time(duration, speed, imp.scale_times.get()));
        // Both labels keep the width of the video's length, which the elapsed time never passes, so the slider between
        // them does not change size as the time ticks over.
        let chars = duration_text.len() as i32;
        if imp.duration_label.width_chars() != chars {
            imp.time_label.set_width_chars(chars);
            imp.time_label.set_xalign(1.0);
            imp.duration_label.set_width_chars(chars);
        }
        imp.time_label.set_label(&format_time(scaled_time(position, speed, imp.scale_times.get())));
        imp.duration_label.set_label(&duration_text);

        let seconds = duration as f64 / MICROS;
        if imp.position.adjustment().upper() != seconds {
            imp.position.set_range(0.0, seconds);
        }
        let held = imp.seeked_at.get().is_some_and(|at| at.elapsed() < SEEK_HOLD);
        if !seeking && !held && (imp.position.value() - position as f64 / MICROS).abs() > 0.01 {
            imp.position.set_value(position as f64 / MICROS);
        }

        self.sync_chapters(position, duration);

        let (volume, muted) = (imp.volume.get(), imp.muted.get());
        set_button(&imp.volume_button, volume_icon(volume, muted), if muted { "Unmute" } else { "Mute" });
        imp.volume_button.set_sensitive(media.as_ref().is_none_or(|media| media.has_audio()));
        if let Some(scale) = imp.volume_scale.get() {
            let shown = if muted { 0.0 } else { volume };
            if (scale.value() - shown).abs() > 0.001 {
                scale.set_value(shown);
            }
            scale.set_show_fill_level(muted);
            scale.set_fill_level(volume);
            if scale.has_css_class("boosted") != (volume > 1.0) {
                if volume > 1.0 {
                    scale.add_css_class("boosted");
                } else {
                    scale.remove_css_class("boosted");
                }
            }
        }
    }

    /// Shows the video's chapters: marks on the position slider, the list in the chapters button's popover, and the chapter
    /// `position` is in. They are made again only when the video or its length changes.
    fn sync_chapters(&self, position: i64, duration: i64) {
        let imp = self.imp();
        let Some(list) = imp.chapter_list.get() else { return };
        let generation = imp
            .media
            .borrow()
            .as_ref()
            .and_then(|media| media.downcast_ref::<MpvStream>())
            .map_or(0, MpvStream::chapters_generation);
        if imp.chapters_key.get() != Some((generation, duration)) {
            imp.chapters_key.set(Some((generation, duration)));
            let chapters = self.chapters();
            imp.position.clear_marks();
            while let Some(row) = list.first_child() {
                list.remove(&row);
            }
            for chapter in &chapters {
                if chapter.start > 0 && duration > 0 {
                    imp.position.add_mark(chapter.start as f64 / MICROS, gtk::PositionType::Bottom, None);
                }
                list.append(&chapter_row(chapter));
            }
            imp.chapters_button.set_visible(!chapters.is_empty());
            if chapters.is_empty() {
                imp.chapters_button.popdown();
            }
            imp.chapters.replace(chapters);
            imp.current_chapter.set(None);
            list.unselect_all();
        }
        let current = chapters::current(&imp.chapters.borrow(), position);
        if imp.current_chapter.replace(current) != current {
            match current.and_then(|index| list.row_at_index(index as i32)) {
                Some(row) => list.select_row(Some(&row)),
                None => list.unselect_all(),
            }
        }
    }

    /// Opens the volume slider, cancelling any pending close.
    fn show_volume(&self) {
        self.cancel_volume_hide();
        self.imp().volume_revealer.set_reveal_child(true);
    }

    /// Closes the volume slider after a short delay, so moving from the button onto the slider keeps it open.
    fn hide_volume_later(&self) {
        let imp = self.imp();
        if imp.volume_hide.borrow().is_some() {
            return;
        }
        let weak = self.downgrade();
        let source = glib::timeout_add_local(VOLUME_HIDE_DELAY, move || {
            let Some(controls) = weak.upgrade() else { return glib::ControlFlow::Break };
            controls.imp().volume_hide.take();
            controls.imp().volume_revealer.set_reveal_child(false);
            glib::ControlFlow::Break
        });
        imp.volume_hide.replace(Some(source));
    }

    fn cancel_volume_hide(&self) {
        if let Some(source) = self.imp().volume_hide.take() {
            source.remove();
        }
    }
}

/// A row of the chapter list: where the chapter starts, and its title.
fn chapter_row(chapter: &Chapter) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let time = gtk::Label::new(Some(&format_time(chapter.start)));
    time.add_css_class("numeric");
    time.add_css_class("dim-label");
    time.set_xalign(1.0);
    time.set_width_chars(7);
    let title = gtk::Label::new(Some(if chapter.title.is_empty() { "Untitled" } else { &chapter.title }));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_width_chars(20);
    title.set_max_width_chars(40);
    row.append(&time);
    row.append(&title);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heat_is_coloured_by_band() {
        let bands = [(0, "rgba(140"), (1, "rgb(60, 190"), (30, "rgb(60, 190"), (31, "rgb(240, 210"), (65, "rgb(240, 210"), (66, "rgb(240, 140"), (85, "rgb(240, 140"), (86, "rgb(225, 55"), (100, "rgb(225, 55")];
        for (heat, colour) in bands {
            assert!(heat_colour(heat).starts_with(colour), "heat {heat}");
        }
        let css = heat_css("position-heat-0", &[0, 50, 100]);
        assert!(css.contains("to right") && css.contains("rgb(225, 55, 50) 83.333%") && css.contains("scale.position-heat-0 trough"));
    }

    #[test]
    fn times_read_as_minutes_and_hours() {
        assert_eq!(format_time(0), "0:00");
        assert_eq!(format_time(65_000_000), "1:05");
        assert_eq!(format_time(3_725_000_000), "1:02:05");
        assert_eq!(format_time(-5), "0:00");
    }

    #[test]
    fn times_grow_or_shrink_with_the_playback_speed() {
        assert_eq!(scaled_time(600_000_000, 0.25, true), 2_400_000_000);
        assert_eq!(scaled_time(600_000_000, 2.0, true), 300_000_000);
        assert_eq!(scaled_time(600_000_000, 0.25, false), 600_000_000);
        assert_eq!(scaled_time(600_000_000, 0.0, true), 600_000_000, "an unknown speed changes nothing");
    }

    #[test]
    fn seeks_stay_within_the_media() {
        const SEEK_STEP: i64 = 5_000_000;
        assert_eq!(seek_target(5_000_000, -SEEK_STEP, 60_000_000), 0);
        assert_eq!(seek_target(55_000_000, SEEK_STEP, 60_000_000), 60_000_000);
        // An unknown duration does not stop a seek forward.
        assert_eq!(seek_target(5_000_000, SEEK_STEP, 0), 5_000_000 + SEEK_STEP);
    }

    #[test]
    fn volume_icon_follows_level_and_mute() {
        assert_eq!(volume_icon(0.8, true), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(0.0, false), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(0.2, false), "audio-volume-low-symbolic");
        assert_eq!(volume_icon(0.5, false), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon(1.0, false), "audio-volume-high-symbolic");
        assert_eq!(volume_icon(2.0, false), "audio-volume-high-symbolic");
    }
}
