//! The volume/brightness on-screen display (GNOME style): a rounded pill
//! with the icon and a level bar near the bottom of the screen. Shown by
//! the media keys, fades out after 1.5 s. Click-through, never focused.

use adw::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub struct Osd {
    window: gtk::ApplicationWindow,
    icon: gtk::Image,
    level: gtk::LevelBar,
    /// the pending hide (1.5 s after the last show)
    hide: RefCell<Option<glib::SourceId>>,
    /// the fade-out, once it runs
    fade: RefCell<Option<adw::TimedAnimation>>,
}

impl Osd {
    pub fn new(app: &adw::Application, monitor: &gdk::Monitor) -> Rc<Osd> {
        let window = gtk::ApplicationWindow::new(app);
        window.add_css_class("osd-window");
        window.init_layer_shell();
        window.set_namespace(Some("splash-osd"));
        window.set_layer(Layer::Overlay);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_anchor(Edge::Bottom, true);
        // a monitor unplugged under it: hidden, not destroyed (set_monitor)
        window.set_hide_on_close(true);

        let icon = gtk::Image::new();
        icon.set_pixel_size(20);
        let level = gtk::LevelBar::new();
        level.set_min_value(0.0);
        level.set_max_value(1.0);
        level.set_hexpand(true);
        level.set_valign(gtk::Align::Center);
        level.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_LOW));
        level.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_HIGH));
        level.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_FULL));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        row.add_css_class("osd-level");
        row.append(&icon);
        row.append(&level);
        window.set_child(Some(&row));
        // click-through: an empty input region once the surface exists
        window.connect_realize(|w| {
            if let Some(s) = w.surface() {
                s.set_input_region(&gtk::cairo::Region::create());
            }
        });
        let osd = Rc::new(Osd { window, icon, level, hide: RefCell::default(), fade: RefCell::default() });
        osd.set_monitor(monitor);
        osd
    }

    /// Show on `monitor` from now on (the primary changed or was resized).
    pub fn set_monitor(&self, monitor: &gdk::Monitor) {
        self.window.set_monitor(Some(monitor));
        self.window.set_margin(Edge::Bottom, (monitor.geometry().height() / 8).max(48));
    }

    /// Show `icon` with `level` (0..1); None hides the bar (e.g. muted).
    pub fn show(self: &Rc<Self>, icon: &str, level: Option<f64>) {
        self.icon.set_icon_name(Some(icon));
        self.level.set_value(level.unwrap_or(0.0).clamp(0.0, 1.0));
        self.level.set_sensitive(level.is_some());
        // a key pressed while it fades out: stop the fade (it would keep
        // lowering the opacity and then hide the window)
        if let Some(fade) = self.fade.borrow_mut().take() {
            fade.pause();
        }
        if let Some(id) = self.hide.borrow_mut().take() {
            id.remove();
        }
        self.window.set_opacity(1.0);
        self.window.present();
        let me = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            me.hide.borrow_mut().take();
            me.fade_out();
        });
        *self.hide.borrow_mut() = Some(id);
    }

    fn fade_out(self: &Rc<Self>) {
        let w = self.window.clone();
        let target = adw::CallbackAnimationTarget::new(move |v| w.set_opacity(1.0 - v));
        let fade = adw::TimedAnimation::new(&self.window, 0.0, 1.0, 250, target);
        let w = self.window.clone();
        fade.connect_done(move |_| w.set_visible(false));
        *self.fade.borrow_mut() = Some(fade.clone());
        fade.play();
    }
}
