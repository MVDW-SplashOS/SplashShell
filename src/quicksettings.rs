//! Quick settings, GNOME 47 style: the status icons in the top bar
//! (network, volume, battery) and their menu - battery level and the
//! system buttons, volume and brightness sliders, the Wi-Fi tile with its
//! network list (connect, password, disconnect), what is playing, Do Not
//! Disturb, the microphone and the sound page with the volume of every app.
//! What is there and in which order is up to the user (qslayout.rs). The media keys
//! (splash-shell --volume-up ...) also land here and show the OSD.

use crate::adwx::FeatureToggle;
use crate::media::Media;
use crate::mixer::{self, Mixer};
use crate::notify::{self, Notifications};
use crate::osd::Osd;
use crate::qslayout::{Editor, Layout, MENU};
use crate::tiling;
use crate::tray::Tray;
use crate::sources;
use crate::system::{self, Backlight, Battery, NetState, Network, Power, Volume};
use gtk::glib;
use adw::prelude::*;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// GNOME's key for the percentage next to the battery
const PERCENT: &str = "show-battery-percentage";
const VOLUME_STEP: f64 = 0.05;
const BRIGHTNESS_STEP: f64 = 0.05;
/// of the menu, whichever page: .quick-settings in style.css with its padding
const WIDTH: i32 = 380;

pub struct QuickSettings {
    pub button: gtk::MenuButton,
    popover: gtk::Popover,
    stack: gtk::Stack,
    /// what is on the main page, by the names of qslayout
    slots: Vec<(&'static str, gtk::Box)>,
    /// their places: tiles in two columns, the rest across both
    grid: gtk::GridLayout,
    editor: Rc<Editor>,
    mixer: Rc<Mixer>,
    _media: Rc<Media>,
    notes: Rc<Notifications>,
    /// where the notifications are when they are not here
    notes_home: gtk::Box,
    /// next to the button in the bar
    pub tray: Rc<Tray>,
    osd: Rc<Osd>,
    // bar icons
    net_icon: gtk::Image,
    vol_icon: gtk::Image,
    bat_icon: gtk::Image,
    /// next to it, when Settings › Power says so
    bat_percent: gtk::Label,
    desktop: gtk::gio::Settings,
    mic_icon: gtk::Image,
    // main page
    bat_box: gtk::Box,
    bat_page_icon: gtk::Image,
    bat_label: gtk::Label,
    vol_button: gtk::Button,
    vol_scale: gtk::Scale,
    mic_button: gtk::Button,
    mic_scale: gtk::Scale,
    bright_scale: gtk::Scale,
    wifi_tile: FeatureToggle,
    // Wi-Fi page
    wifi_list: gtk::ListBox,
    wifi_switch: gtk::Switch,
    screenshot: gtk::Button,
    pw_revealer: gtk::Revealer,
    pw_title: gtk::Label,
    pw_entry: gtk::PasswordEntry,
    wifi_status: gtk::Label,
    // state
    volume: Cell<Option<Volume>>,
    microphone: Cell<Option<Volume>>,
    /// an app listens to the microphone
    recording: Cell<bool>,
    has_battery: Cell<bool>,
    net: RefCell<NetState>,
    backlight: Option<Backlight>,
    pending_ssid: RefCell<Option<String>>,
    /// volume steps waiting for the level being read (key repeat)
    pending_volume_step: Cell<Option<f64>>,
    /// set while the code moves a slider/switch, so its handler does nothing
    updating: Cell<bool>,
    _power: RefCell<Option<Rc<Power>>>,
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tooltip));
    b
}

/// Half as wide as the menu, two next to each other.
fn is_tile(name: &str) -> bool {
    matches!(name, "wifi" | "do-not-disturb" | "tiling")
}

/// Column, row and width of each of `shown`, from top to bottom: two tiles
/// that follow each other share a row, a tile by itself takes all of it.
fn places(shown: &[&str]) -> Vec<(i32, i32, i32)> {
    let (mut out, mut row, mut i) = (Vec::new(), 0, 0);
    while i < shown.len() {
        if is_tile(shown[i]) && shown.get(i + 1).is_some_and(|n| is_tile(n)) {
            out.extend([(0, row, 1), (1, row, 1)]);
            i += 2;
        } else {
            out.push((0, row, 2));
            i += 1;
        }
        row += 1;
    }
    out
}

fn slider() -> gtk::Scale {
    let s = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
    s.set_draw_value(false);
    s.set_hexpand(true);
    s
}

impl QuickSettings {

    /// `system_action`: settings / logout / reboot / poweroff.
    pub fn new(osd: Rc<Osd>, notes: &Rc<Notifications>, notes_home: &gtk::Box, system_action: impl Fn(&str) + Clone + 'static) -> Rc<QuickSettings> {
        // ---- bar icons ------------------------------------------------------
        let net_icon = gtk::Image::from_icon_name("network-wired-disconnected-symbolic");
        let vol_icon = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        let bat_icon = gtk::Image::from_icon_name("battery-missing-symbolic");
        bat_icon.set_visible(false);
        // as everywhere: somebody may be listening
        let mic_icon = gtk::Image::builder().icon_name("audio-input-microphone-symbolic").visible(false).css_classes(["recording"]).build();
        let status = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        status.append(&mic_icon);
        status.append(&net_icon);
        status.append(&vol_icon);
        status.append(&bat_icon);
        let bat_percent = gtk::Label::builder().visible(false).css_classes(["numeric"]).build();
        status.append(&bat_percent);
        let desktop = gtk::gio::Settings::new("org.gnome.desktop.interface");
        status.append(&gtk::Image::from_icon_name("system-shutdown-symbolic"));

        // ---- main page ------------------------------------------------------
        let popover = gtk::Popover::builder().has_arrow(false).build();
        popover.add_css_class("quick-settings-popover");

        let bat_page_icon = gtk::Image::new();
        let bat_label = gtk::Label::new(None);
        let bat_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bat_box.add_css_class("qs-battery");
        bat_box.append(&bat_page_icon);
        bat_box.append(&bat_label);
        bat_box.set_visible(false);

        // what the menu is for on the left, the machine itself on the right
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let round = |icon: &str, tooltip: &str| {
            let b = icon_button(icon, tooltip);
            b.add_css_class("circular");
            b
        };
        let settings = round("emblem-system-symbolic", "Settings");
        let screenshot = round("camera-photo-symbolic", "Take a Screenshot");
        let edit = round("document-edit-symbolic", "Edit");
        for b in [&settings, &screenshot, &edit] {
            header.append(b);
        }
        bat_box.set_hexpand(true);
        bat_box.set_halign(gtk::Align::End);
        header.append(&bat_box);
        let power_button = gtk::ToggleButton::builder().icon_name("system-shutdown-symbolic").tooltip_text("Power Off or Log Out").halign(gtk::Align::End).css_classes(["circular"]).build();
        header.append(&power_button);
        // without a battery nothing else keeps it on the right
        bat_box.bind_property("visible", &power_button, "hexpand").invert_boolean().sync_create().build();

        // the three that end the session, one press away from a slip
        let ends = gtk::Box::builder().spacing(8).homogeneous(true).css_classes(["qs-power"]).build();
        let act = |b: &gtk::Button, action: &'static str| {
            let (popover, f) = (popover.clone(), system_action.clone());
            b.connect_clicked(move |_| {
                popover.popdown();
                f(action);
            });
        };
        act(&settings, "settings");
        for (icon, label, action) in [
            ("system-log-out-symbolic", "Log Out", "logout"),
            ("system-reboot-symbolic", "Restart", "reboot"),
            ("system-shutdown-symbolic", "Power Off", "poweroff"),
        ] {
            let inside = gtk::Box::new(gtk::Orientation::Vertical, 6);
            inside.append(&gtk::Image::from_icon_name(icon));
            inside.append(&gtk::Label::new(Some(label)));
            let b = gtk::Button::builder().child(&inside).build();
            act(&b, action);
            ends.append(&b);
        }
        let ends = gtk::Revealer::builder().child(&ends).build();
        power_button.bind_property("active", &ends, "reveal-child").build();
        popover.connect_closed(move |_| power_button.set_active(false));

        let vol_button = icon_button("audio-volume-high-symbolic", "Mute");
        vol_button.add_css_class("flat");
        vol_button.add_css_class("circular");
        let vol_scale = slider();
        let vol_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        vol_row.add_css_class("slider-row");
        vol_row.add_css_class("qs-slider");
        vol_row.append(&vol_button);
        vol_row.append(&vol_scale);
        let sound = icon_button("go-next-symbolic", "Sound Devices and Apps");
        sound.add_css_class("flat");
        sound.add_css_class("circular");
        vol_row.append(&sound);

        let mic_button = icon_button("audio-input-microphone-symbolic", "Mute the Microphone");
        mic_button.add_css_class("flat");
        mic_button.add_css_class("circular");
        let mic_scale = slider();
        let mic_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        mic_row.add_css_class("slider-row");
        mic_row.add_css_class("qs-slider");
        mic_row.append(&mic_button);
        mic_row.append(&mic_scale);

        let bright_icon = gtk::Image::from_icon_name("display-brightness-symbolic");
        let bright_scale = slider();
        let bright_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bright_row.add_css_class("slider-row");
        bright_row.add_css_class("qs-slider");
        bright_row.append(&bright_icon);
        bright_row.append(&bright_scale);
        let backlight = Backlight::find();
        bright_row.set_visible(backlight.is_some());

        // Wi-Fi tile (SplashAdwaita's AdwFeatureToggle): on/off + network list
        let wifi_tile = FeatureToggle::new("Wi-Fi", true);
        wifi_tile.set_icon_name("network-wireless-signal-excellent-symbolic");
        wifi_tile.set_visible(false);

        let main = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["quick-settings"]).build();
        main.append(&header);
        main.append(&ends);
        let grid = gtk::GridLayout::builder().column_homogeneous(true).column_spacing(10).row_spacing(10).build();
        let all = gtk::Box::builder().layout_manager(&grid).css_classes(["qs-slots"]).build();
        main.append(&all);
        let dnd_tile = FeatureToggle::new("Do Not Disturb", false);
        dnd_tile.set_icon_name("notifications-disabled-symbolic");
        let tiling_tile = FeatureToggle::new("Tiling", false);
        tiling_tile.set_icon_name("view-dual-symbolic");
        let media = Media::new();
        let notes_here = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let slots: Vec<(&'static str, gtk::Box)> = MENU
            .iter()
            .map(|k| {
                let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
                let child: &gtk::Widget = match k.0 {
                    "media" => media.widget.upcast_ref(),
                    "volume" => vol_row.upcast_ref(),
                    "microphone" => mic_row.upcast_ref(),
                    "brightness" => bright_row.upcast_ref(),
                    "wifi" => wifi_tile.upcast_ref(),
                    "do-not-disturb" => dnd_tile.upcast_ref(),
                    "tiling" => tiling_tile.upcast_ref(),
                    _ => notes_here.upcast_ref(),
                };
                slot.append(child);
                all.append(&slot);
                (k.0, slot)
            })
            .collect();

        // ---- Wi-Fi page -----------------------------------------------------
        let back = icon_button("go-previous-symbolic", "Back");
        back.add_css_class("flat");
        back.add_css_class("circular");
        let wifi_head_title = gtk::Label::new(Some("Wi-Fi"));
        wifi_head_title.add_css_class("heading");
        wifi_head_title.set_hexpand(true);
        wifi_head_title.set_xalign(0.0);
        let wifi_switch = gtk::Switch::new();
        wifi_switch.set_valign(gtk::Align::Center);
        let wifi_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        wifi_head.append(&back);
        wifi_head.append(&wifi_head_title);
        wifi_head.append(&wifi_switch);

        let wifi_list = gtk::ListBox::new();
        wifi_list.add_css_class("boxed-list");
        wifi_list.set_selection_mode(gtk::SelectionMode::None);
        let list_scroll = gtk::ScrolledWindow::builder()
            .child(&wifi_list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .build();

        let pw_title = gtk::Label::new(None);
        pw_title.set_xalign(0.0);
        pw_title.add_css_class("dim-label");
        let pw_entry = gtk::PasswordEntry::new();
        pw_entry.set_show_peek_icon(true);
        pw_entry.set_hexpand(true);
        let pw_connect = gtk::Button::with_label("Connect");
        pw_connect.add_css_class("suggested-action");
        let pw_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        pw_row.append(&pw_entry);
        pw_row.append(&pw_connect);
        let pw_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        pw_box.append(&pw_title);
        pw_box.append(&pw_row);
        let pw_revealer = gtk::Revealer::builder().child(&pw_box).reveal_child(false).build();

        let wifi_status = gtk::Label::new(None);
        wifi_status.set_wrap(true);
        wifi_status.set_xalign(0.0);
        wifi_status.add_css_class("dim-label");
        wifi_status.set_visible(false);

        let wifi_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        wifi_page.add_css_class("quick-settings");
        wifi_page.append(&wifi_head);
        wifi_page.append(&list_scroll);
        wifi_page.append(&pw_revealer);
        wifi_page.append(&wifi_status);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vhomogeneous(false);
        stack.set_interpolate_size(true);
        stack.add_named(&main, Some("main"));
        stack.add_named(&wifi_page, Some("wifi"));
        let (mixer, editor) = (Mixer::new(), Editor::new());
        stack.add_named(&mixer.page, Some("sound"));
        stack.add_named(&editor.page, Some("edit"));
        // a long network or song name must not make it wider
        popover.set_child(Some(&adw::Clamp::builder().child(&stack).maximum_size(WIDTH).tightening_threshold(WIDTH).build()));

        let button = gtk::MenuButton::builder().child(&status).popover(&popover).build();
        button.add_css_class("panel-button");

        let qs = Rc::new(QuickSettings {
            button,
            popover,
            stack,
            slots,
            grid,
            editor,
            mixer,
            _media: media,
            notes: notes.clone(),
            notes_home: notes_home.clone(),
            tray: Tray::new(),
            osd,
            net_icon,
            vol_icon,
            bat_icon,
            bat_percent,
            desktop,
            mic_icon,
            bat_box,
            bat_page_icon,
            bat_label,
            vol_button,
            vol_scale,
            mic_button,
            mic_scale,
            bright_scale,
            wifi_tile,
            wifi_list,
            wifi_switch,
            screenshot,
            pw_revealer,
            pw_title,
            pw_entry,
            wifi_status,
            volume: Cell::new(None),
            microphone: Cell::new(None),
            recording: Cell::new(false),
            has_battery: Cell::new(false),
            net: RefCell::new(NetState::default()),
            backlight,
            pending_ssid: RefCell::new(None),
            pending_volume_step: Cell::new(None),
            updating: Cell::new(false),
            _power: RefCell::new(None),
        });

        // ---- handlers -------------------------------------------------------
        let q = qs.clone();
        qs.vol_scale.connect_value_changed(move |s| {
            if q.updating.get() {
                return;
            }
            let level = s.value();
            system::volume_set(level);
            q.show_volume(Some(Volume { level, muted: false }), false);
        });
        let q = qs.clone();
        qs.vol_button.connect_clicked(move |_| {
            system::volume_toggle_mute();
            if let Some(mut v) = q.volume.get() {
                v.muted = !v.muted;
                q.show_volume(Some(v), false);
            }
        });
        let q = qs.clone();
        qs.mic_scale.connect_value_changed(move |s| {
            if !q.updating.get() {
                system::level_set(system::MICROPHONE, s.value());
                q.show_microphone(Some(Volume { level: s.value(), muted: false }), false);
            }
        });
        let q = qs.clone();
        qs.mic_button.connect_clicked(move |_| {
            system::level_toggle_mute(system::MICROPHONE);
            if let Some(mut v) = q.microphone.get() {
                v.muted = !v.muted;
                q.show_microphone(Some(v), false);
            }
        });
        tiling_tile.connect_toggled(|t| tiling::switch(t.is_active()));
        tiling::connect_changed(move |on| {
            tiling_tile.set_active(on);
            tiling_tile.set_subtitle(if on { "On" } else { "Off" });
        });
        let n = qs.notes.clone();
        dnd_tile.connect_toggled(move |t| n.set_quiet(t.is_active()));
        qs.notes.connect_changed(move |_, quiet| {
            dnd_tile.set_active(quiet);
            dnd_tile.set_subtitle(if quiet { "On" } else { "Off" });
        });
        let q = qs.clone();
        sound.connect_clicked(move |_| {
            q.mixer.refresh();
            q.stack.set_visible_child_name("sound");
        });
        let q = qs.clone();
        edit.connect_clicked(move |_| q.stack.set_visible_child_name("edit"));
        for b in [&qs.mixer.back, &qs.editor.back] {
            let q = qs.clone();
            b.connect_clicked(move |_| q.stack.set_visible_child_name("main"));
        }
        // hidden ones must not leave a gap
        for (_, slot) in &qs.slots {
            let q = qs.clone();
            if let Some(c) = slot.first_child() {
                c.connect_visible_notify(move |_| q.show_slots(&q.editor.layout.borrow()));
            }
        }
        let q = qs.clone();
        qs.editor.connect_changed(move |l| q.arrange(l));
        let q = qs.clone();
        qs.bright_scale.connect_value_changed(move |s| {
            if q.updating.get() {
                return;
            }
            if let Some(b) = &q.backlight {
                b.set(s.value());
            }
        });
        // only user clicks: setting the state from NetworkManager is silent
        qs.wifi_tile.connect_toggled(|t| system::wifi_set_enabled(t.is_active()));
        let q = qs.clone();
        qs.wifi_switch.connect_active_notify(move |s| {
            if !q.updating.get() {
                system::wifi_set_enabled(s.is_active());
                if s.is_active() {
                    let q = q.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || q.reload_networks(true));
                } else {
                    q.fill_networks(Vec::new());
                }
            }
        });
        let q = qs.clone();
        qs.wifi_tile.connect_menu_activated(move |_| {
            q.pw_revealer.set_reveal_child(false);
            q.wifi_status.set_visible(false);
            q.stack.set_visible_child_name("wifi");
            q.reload_networks(true);
        });
        let q = qs.clone();
        back.connect_clicked(move |_| q.stack.set_visible_child_name("main"));
        let q = qs.clone();
        qs.popover.connect_closed(move |_| {
            q.stack.set_visible_child_name("main");
            q.pw_entry.set_text("");
            q.pw_revealer.set_reveal_child(false);
        });
        let q = qs.clone();
        qs.popover.connect_show(move |_| {
            if q.notes.panel.is_ancestor(&q.popover) {
                q.notes.opened();
            }
            q.refresh_volume();
            q.refresh_microphone();
            q.refresh_brightness();
            q.refresh_net();
        });
        let connect_pw = {
            let q = qs.clone();
            move || {
                let Some(ssid) = q.pending_ssid.borrow().clone() else { return };
                let pw = q.pw_entry.text().to_string();
                if pw.is_empty() {
                    return;
                }
                q.connect(&ssid, Some(pw), false);
            }
        };
        let c = connect_pw.clone();
        pw_connect.connect_clicked(move |_| c());
        qs.pw_entry.connect_activate(move |_| connect_pw());

        // ---- watchers -------------------------------------------------------
        let q = qs.clone();
        let r = qs.clone();
        let sound_changed = move || {
            q.refresh_volume();
            q.refresh_microphone();
            if q.mixer.page.is_mapped() {
                q.mixer.refresh();
            }
        };
        system::volume_watch(sound_changed, move || r.refresh_recording());
        let q = qs.clone();
        system::net_watch(move || q.refresh_net());
        let q = qs.clone();
        let weak = Rc::downgrade(&qs);
        qs.desktop.connect_changed(Some(PERCENT), move |_, _| {
            if let Some(q) = weak.upgrade() {
                q.show_percent();
            }
        });
        let power = Power::new(move |b| q.show_battery(&b));
        *qs._power.borrow_mut() = Some(power);
        qs.refresh_volume();
        qs.refresh_recording();
        qs.refresh_net();
        qs.refresh_brightness();
        qs
    }

    // ---- what is there ----------------------------------------------------------
    fn arrange(&self, l: &Layout) {
        // the notifications are in one place at a time
        let here = l.shows("notifications");
        let there = self.slots.iter().find(|s| s.0 == "notifications").and_then(|s| s.1.first_child()).and_downcast::<gtk::Box>();
        if let Some(there) = there.filter(|_| here != self.notes.panel.is_ancestor(&self.popover) || self.notes.panel.parent().is_none()) {
            if let Some(old) = self.notes.panel.parent().and_downcast::<gtk::Box>() {
                old.remove(&self.notes.panel);
            }
            if here { there.append(&self.notes.panel) } else { self.notes_home.prepend(&self.notes.panel) }
            self.notes.panel.set_height_request(if here { 260 } else { 400 });
            self.notes.panel.set_width_request(if here { -1 } else { notify::WIDTH });
        }
        self.show_slots(l);
        self.tray.widget.set_visible(l.shows("bar-indicators"));
        self.net_icon.set_visible(l.shows("bar-network"));
        self.vol_icon.set_visible(l.shows("bar-volume"));
        self.bat_icon.set_visible(l.shows("bar-battery") && self.has_battery.get());
        self.show_percent();
    }

    fn show_slots(&self, l: &Layout) {
        for (name, slot) in &self.slots {
            let wanted = l.shows(name) || *name == "microphone" && self.recording.get();
            slot.set_visible(wanted && slot.first_child().is_some_and(|c| c.get_visible()));
        }
        let slot = |name: &str| self.slots.iter().find(|s| s.0 == name && s.1.get_visible()).map(|s| &s.1);
        let shown: Vec<&str> = l.menu.iter().map(|m| m.0).filter(|n| slot(n).is_some()).collect();
        for (name, (column, row, width)) in shown.iter().zip(places(&shown)) {
            let Some(at) = slot(name).and_then(|s| self.grid.layout_child(s).downcast::<gtk::GridLayoutChild>().ok()) else { continue };
            at.set_column(column);
            at.set_row(row);
            at.set_column_span(width);
        }
    }

    // ---- microphone -------------------------------------------------------------
    fn refresh_recording(self: &Rc<Self>) {
        let q = self.clone();
        mixer::recording(move |on| {
            q.recording.set(on);
            q.mic_icon.set_visible(on);
            q.show_slots(&q.editor.layout.borrow());
            q.refresh_microphone();
        });
    }

    fn refresh_microphone(self: &Rc<Self>) {
        let q = self.clone();
        if self.mic_button.is_mapped() || self.recording.get() {
            system::level_get(system::MICROPHONE, move |v| q.show_microphone(v, true));
        }
    }

    fn show_microphone(&self, v: Option<Volume>, move_slider: bool) {
        self.microphone.set(v);
        self.mic_button.set_icon_name(system::microphone_icon(v));
        self.mic_scale.set_sensitive(v.is_some());
        if let Some(v) = v.filter(|_| move_slider) {
            self.updating.set(true);
            self.mic_scale.set_value(v.level);
            self.updating.set(false);
        }
    }

    // ---- volume ---------------------------------------------------------------
    fn refresh_volume(self: &Rc<Self>) {
        let q = self.clone();
        system::volume_get(move |v| q.show_volume(v, true));
    }

    fn show_volume(&self, v: Option<Volume>, move_slider: bool) {
        sources::publish("volume", v.map_or(Value::Null, |v| json!({ "level": v.level, "muted": v.muted })));
        self.volume.set(v);
        let icon = system::volume_icon(v);
        self.vol_icon.set_icon_name(Some(icon));
        self.vol_button.set_icon_name(icon);
        self.vol_scale.set_sensitive(v.is_some());
        if move_slider {
            if let Some(v) = v {
                self.updating.set(true);
                self.vol_scale.set_value(v.level);
                self.updating.set(false);
            }
        }
    }

    /// The level is read fresh (another app may have changed it); steps
    /// that come in while it is being read (key repeat) add up instead of
    /// all starting from the same old level.
    pub fn volume_step(self: &Rc<Self>, delta: f64) {
        if let Some(pending) = self.pending_volume_step.get() {
            self.pending_volume_step.set(Some(pending + delta));
            return;
        }
        self.pending_volume_step.set(Some(delta));
        let q = self.clone();
        system::volume_get(move |v| {
            let delta = q.pending_volume_step.take().unwrap_or(0.0);
            let Some(v) = v else { return };
            let level = ((v.level + delta) / VOLUME_STEP).round() * VOLUME_STEP;
            let level = level.clamp(0.0, 1.0);
            system::volume_set(level);
            let nv = Volume { level, muted: false };
            q.show_volume(Some(nv), true);
            q.osd.show(system::volume_icon(Some(nv)), Some(level));
        });
    }

    pub fn connect_screenshot(&self, f: impl Fn() + Clone + 'static) {
        let popover = self.popover.clone();
        self.screenshot.connect_clicked(move |_| {
            popover.popdown();
            // the menu itself is not what anybody wants a picture of
            glib::timeout_add_local_once(std::time::Duration::from_millis(250), f.clone());
        });
    }

    pub fn volume_up(self: &Rc<Self>) {
        self.volume_step(VOLUME_STEP);
    }

    pub fn volume_down(self: &Rc<Self>) {
        self.volume_step(-VOLUME_STEP);
    }

    pub fn volume_mute(self: &Rc<Self>) {
        let q = self.clone();
        system::volume_get(move |v| {
            let Some(mut v) = v else { return };
            system::volume_toggle_mute();
            v.muted = !v.muted;
            q.show_volume(Some(v), true);
            q.osd.show(system::volume_icon(Some(v)), if v.muted { None } else { Some(v.level) });
        });
    }

    // ---- brightness -------------------------------------------------------------
    fn refresh_brightness(&self) {
        if let Some(b) = &self.backlight {
            self.updating.set(true);
            self.bright_scale.set_value(b.get());
            self.updating.set(false);
        }
    }

    pub fn brightness_step(self: &Rc<Self>, delta: f64) {
        let Some(b) = &self.backlight else { return };
        let level = (((b.get() + delta) / BRIGHTNESS_STEP).round() * BRIGHTNESS_STEP).clamp(0.01, 1.0);
        b.set(level);
        self.updating.set(true);
        self.bright_scale.set_value(level);
        self.updating.set(false);
        self.osd.show("display-brightness-symbolic", Some(level));
    }

    pub fn brightness_up(self: &Rc<Self>) {
        self.brightness_step(BRIGHTNESS_STEP);
    }

    pub fn brightness_down(self: &Rc<Self>) {
        self.brightness_step(-BRIGHTNESS_STEP);
    }

    // ---- battery ----------------------------------------------------------------
    fn show_battery(&self, b: &Battery) {
        let known = || json!({ "level": b.percent / 100.0, "charging": b.charging, "full": b.full });
        sources::publish("battery", if b.present { known() } else { Value::Null });
        self.has_battery.set(b.present);
        self.bat_icon.set_visible(b.present && self.editor.layout.borrow().shows("bar-battery"));
        self.bat_box.set_visible(b.present);
        self.show_percent();
        if !b.present {
            return;
        }
        self.bat_icon.set_icon_name(Some(&b.icon));
        self.bat_page_icon.set_icon_name(Some(&b.icon));
        let pct = b.percent.round() as i64;
        let text = if b.full {
            "Fully charged".to_string()
        } else if b.charging {
            format!("{pct} %  ·  Charging")
        } else {
            format!("{pct} %")
        };
        self.bat_percent.set_text(&format!("{pct} %"));
        self.bat_label.set_text(&text);
        self.bat_icon.set_tooltip_text(Some(&text));
    }

    /// Only next to the icon.
    fn show_percent(&self) {
        self.bat_percent.set_visible(self.bat_icon.get_visible() && self.desktop.boolean(PERCENT));
    }

    // ---- network ----------------------------------------------------------------
    fn refresh_net(self: &Rc<Self>) {
        let q = self.clone();
        system::net_get(move |st| q.show_net(st));
    }

    fn show_net(self: &Rc<Self>, st: NetState) {
        // not which network: that says where somebody is
        let signal = st.wifi_active.as_ref().map(|(_, s)| *s as f64 / 100.0);
        let kind = if st.wired { "wired" } else if signal.is_some() { "wifi" } else { "none" };
        sources::publish("network", json!({ "kind": kind, "signal": signal }));
        self.net_icon.set_icon_name(Some(st.icon()));
        self.wifi_tile.set_visible(st.wifi_hw);
        self.wifi_tile.set_active(st.wifi_enabled);
        self.updating.set(true);
        self.wifi_switch.set_active(st.wifi_enabled);
        self.updating.set(false);
        let (icon, sub) = if !st.wifi_enabled {
            ("network-wireless-disabled-symbolic", "Off".to_string())
        } else if let Some((ssid, s)) = &st.wifi_active {
            (system::signal_icon(*s), ssid.clone())
        } else if st.connecting {
            ("network-wireless-acquiring-symbolic", "Connecting…".to_string())
        } else {
            ("network-wireless-offline-symbolic", "Not connected".to_string())
        };
        self.wifi_tile.set_icon_name(icon);
        self.wifi_tile.set_subtitle(&sub);
        *self.net.borrow_mut() = st;
        if self.stack.visible_child_name().as_deref() == Some("wifi") && self.popover.is_visible() {
            self.reload_networks(false);
        }
    }

    fn reload_networks(self: &Rc<Self>, rescan: bool) {
        if !self.net.borrow().wifi_enabled {
            self.fill_networks(Vec::new());
            return;
        }
        let q = self.clone();
        system::wifi_list(rescan, move |nets| q.fill_networks(nets));
    }

    fn fill_networks(self: &Rc<Self>, nets: Vec<Network>) {
        while let Some(r) = self.wifi_list.first_child() {
            self.wifi_list.remove(&r);
        }
        if nets.is_empty() {
            let row = adw::ActionRow::builder()
                .title(if self.net.borrow().wifi_enabled { "Looking for networks…" } else { "Wi-Fi is off" })
                .build();
            self.wifi_list.append(&row);
            return;
        }
        for n in nets {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&n.ssid))
                .activatable(true)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(system::signal_icon(n.signal)));
            if n.secure {
                let lock = gtk::Image::from_icon_name("network-wireless-encrypted-symbolic");
                lock.add_css_class("dim-label");
                row.add_suffix(&lock);
            }
            if n.active {
                row.set_subtitle("Connected - click to disconnect");
                row.add_suffix(&gtk::Image::from_icon_name("object-select-symbolic"));
            } else if n.known {
                row.set_subtitle("Saved");
            }
            let q = self.clone();
            row.connect_activated(move |_| q.network_clicked(&n));
            self.wifi_list.append(&row);
        }
    }

    fn network_clicked(self: &Rc<Self>, n: &Network) {
        self.wifi_status.set_visible(false);
        if n.active {
            system::wifi_disconnect(&n.ssid);
            return;
        }
        if n.secure && !n.known {
            *self.pending_ssid.borrow_mut() = Some(n.ssid.clone());
            self.pw_title.set_text(&format!("Password for “{}”", n.ssid));
            self.pw_entry.set_text("");
            self.pw_revealer.set_reveal_child(true);
            self.pw_entry.grab_focus();
            return;
        }
        self.connect(&n.ssid, None, n.known);
    }

    fn connect(self: &Rc<Self>, ssid: &str, password: Option<String>, known: bool) {
        self.wifi_status.set_text(&format!("Connecting to “{ssid}”…"));
        self.wifi_status.set_visible(true);
        let q = self.clone();
        let name = ssid.to_string();
        let with_password = password.is_some();
        system::wifi_connect(ssid, password.as_deref(), known, move |ok, err| {
            if ok {
                q.wifi_status.set_visible(false);
                q.pw_revealer.set_reveal_child(false);
                q.pw_entry.set_text("");
                q.refresh_net();
            } else {
                if !known {
                    // a failed first attempt must not leave a saved
                    // profile with a wrong password behind
                    system::run(&["nmcli", "connection", "delete", "id", &name], |_| {});
                }
                // a rejected password makes nmcli ask again; it reads the
                // end of its input and exits without a message
                let wrong_password = (with_password && err.is_empty())
                    || err.contains("Secrets were required")
                    || err.contains("password");
                let msg = if wrong_password {
                    format!("Could not connect to “{name}”: wrong password?")
                } else {
                    format!("Could not connect to “{name}”. {}", err.lines().last().unwrap_or(""))
                };
                q.wifi_status.set_text(&msg);
                q.wifi_status.set_visible(true);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_in_pairs() {
        assert_eq!(places(&["volume", "wifi", "do-not-disturb"]), [(0, 0, 2), (0, 1, 1), (1, 1, 1)]);
        // alone, or with something in between: all of the row
        assert_eq!(places(&["volume", "do-not-disturb"]), [(0, 0, 2), (0, 1, 2)]);
        assert_eq!(places(&["wifi", "volume", "do-not-disturb"]), [(0, 0, 2), (0, 1, 2), (0, 2, 2)]);
        assert!(places(&[]).is_empty());
    }
}
