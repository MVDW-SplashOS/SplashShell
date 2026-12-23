//! The top bar, GNOME 47 style: the Activities button with the workspace
//! indicator (a pill for the current workspace, dots for the others) on the
//! left, the clock (popover: notifications, calendar) in the middle, the system status
//! button (quick settings: network, volume, brightness, battery, power) on
//! the right. A frosted strip on the desktop (Wayfire blurs what is behind
//! it), transparent over the overview's backdrop. Pushing the pointer into
//! the top-left corner opens the overview (Wayfire's hotspot, wayfire.ini).

use crate::adwx::WorkspaceIndicator;
use crate::motion::Motion;
use crate::notify::Notifications;
use crate::osd::Osd;
use crate::quicksettings::QuickSettings;
use std::cell::Cell;
use crate::recorder::clock;
use crate::screenshot::Screenshots;
use std::rc::Rc;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

pub struct TopBar {
    pub window: gtk::ApplicationWindow,
    pub activities: gtk::Button,
    pub motion: Motion,
    pub quick: Rc<QuickSettings>,
    clock_button: gtk::MenuButton,
    indicator: WorkspaceIndicator,
    bar: gtk::CenterBox,
    /// while the screen is recorded: for how long; it ends it
    recording: gtk::Button,
}

impl TopBar {
    /// Show `count` workspaces with `current` highlighted.
    pub fn set_workspaces(&self, current: i64, count: i64) {
        self.indicator.set(current, count);
    }

    /// The overview is on the overlay layer. A menu is on the layer of its
    /// bar: on the top layer the search field was drawn over an open menu,
    /// and took its clicks. Back on the desktop the bar goes under
    /// fullscreen windows again.
    pub fn set_overview(&self, open: bool) {
        self.window.set_layer(if open { Layer::Overlay } else { Layer::Top });
        if open {
            self.bar.add_css_class("translucent");
            self.activities.add_css_class("checked");
        } else {
            self.bar.remove_css_class("translucent");
            self.activities.remove_css_class("checked");
        }
    }

    /// Move to `monitor` (the primary changed). A bar whose monitor was
    /// unplugged was hidden; this shows it again.
    pub fn set_monitor(&self, monitor: &gdk::Monitor) {
        self.window.set_monitor(Some(monitor));
        self.window.present();
    }

    /// Super+V (GNOME: the notification list / calendar).
    pub fn toggle_calendar(&self) {
        toggle_menu(&self.clock_button);
    }

    /// Super+S (GNOME: the quick settings).
    pub fn toggle_quick_settings(&self) {
        toggle_menu(&self.quick.button);
    }

    /// The camera in the quick settings, and what says that it records.
    pub fn connect_screenshots(&self, s: &Rc<Screenshots>) {
        let time = gtk::Label::builder().css_classes(["numeric"]).build();
        let inside = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        inside.append(&time);
        inside.append(&gtk::Image::from_icon_name("media-playback-stop-symbolic"));
        self.recording.set_child(Some(&inside));
        let recorder = Rc::downgrade(&s.recorder);
        self.recording.connect_clicked(move |_| {
            if let Some(r) = recorder.upgrade() {
                r.stop();
            }
        });
        let button = self.recording.clone();
        s.recorder.connect_changed(move |seconds| {
            button.set_visible(seconds.is_some());
            time.set_text(&clock(seconds.unwrap_or(0)));
        });
        let shots = Rc::downgrade(s);
        self.quick.connect_screenshot(move || {
            if let Some(s) = shots.upgrade() {
                s.open(false);
            }
        });
    }

    /// Scrolling on the workspace indicator switches workspace.
    pub fn connect_scroll(&self, f: impl Fn(i64) + 'static) {
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        scroll.connect_scroll(move |_, _, dy| {
            f(if dy > 0.0 { 1 } else { -1 });
            glib::Propagation::Stop
        });
        self.activities.add_controller(scroll);
    }
}

pub fn new(app: &adw::Application, monitor: &gdk::Monitor, osd: Rc<Osd>, notes: &Rc<Notifications>) -> TopBar {
    let window = gtk::ApplicationWindow::new(app);
    window.add_css_class("topbar-window");
    window.init_layer_shell();
    window.set_namespace(Some("splash-topbar"));
    window.set_layer(Layer::Top);
    window.set_monitor(Some(monitor));
    for edge in [Edge::Top, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.auto_exclusive_zone_enable();
    // a monitor unplugged under it: hidden, not destroyed (set_monitor)
    window.set_hide_on_close(true);
    // OnDemand, not None: the popovers (calendar, quick settings) take the
    // keyboard while open. With None the bar never gets it back when one
    // closes, so the release of the Escape that closed it went nowhere: GTK
    // kept "repeating" Escape and closed every later popover the moment it
    // opened - they could not be opened again. (Switching to OnDemand only
    // while a popover is open does not help: the bar must already have the
    // keyboard when the popover closes.)
    window.set_keyboard_mode(KeyboardMode::OnDemand);

    // ---- Activities: the workspace indicator --------------------------
    let indicator = WorkspaceIndicator::default();
    let activities = gtk::Button::builder().child(&indicator).build();
    activities.add_css_class("panel-button");
    activities.set_tooltip_text(Some("Activities"));

    // ---- clock --------------------------------------------------------
    let clock = gtk::Label::new(None);
    let calendar = gtk::Calendar::new();
    // GNOME's date menu: today's weekday and date above the calendar
    let date = gtk::Label::builder().xalign(0.0).build();
    date.add_css_class("calendar-date");
    let cal_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cal_box.append(&date);
    cal_box.append(&calendar);
    let cal_popover = gtk::Popover::builder().has_arrow(false).build();
    cal_popover.add_css_class("glass");
    // GNOME's date menu: the notifications on the left
    let menu = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    // (put there by the quick settings, which can have them, too)
    menu.append(&cal_box);
    cal_popover.set_child(Some(&menu));
    {
        // opening it goes back to today
        let (calendar, date, notes) = (calendar.clone(), date.clone(), notes.clone());
        cal_popover.connect_show(move |p| {
            if notes.panel.is_ancestor(p) {
                notes.opened();
            }
            if let Ok(now) = glib::DateTime::now_local() {
                calendar.select_day(&now);
                date.set_text(&now.format("%A\n%B %-d %Y").map(|s| s.to_string()).unwrap_or_default());
            }
        });
    }
    // a dot for new notifications, a crossed bell for Do Not Disturb; as
    // wide on the other side, so that the clock stays in the middle
    let mark = gtk::Image::builder().pixel_size(14).width_request(14).build();
    let clock_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    clock_box.append(&gtk::Box::builder().width_request(14).build());
    clock_box.append(&clock);
    clock_box.append(&mark);
    notes.connect_changed(move |unread, quiet| {
        mark.set_icon_name(match (unread, quiet) {
            (_, true) => Some("notifications-disabled-symbolic"),
            (true, _) => Some("media-record-symbolic"),
            _ => None,
        });
    });
    let clock_button = gtk::MenuButton::builder()
        .child(&clock_box)
        .popover(&cal_popover)
        .build();
    clock_button.add_css_class("panel-button");
    let desktop = gtk::gio::Settings::new("org.gnome.desktop.interface");
    let tick = {
        let clock = clock.clone();
        move || {
            if let Ok(now) = glib::DateTime::now_local() {
                clock.set_text(&now.format(&clock_format(|key| desktop.boolean(key), desktop.string("clock-format") == "12h")).map(|s| s.to_string()).unwrap_or_default());
            }
        }
    };
    tick();
    glib::timeout_add_seconds_local(1, move || {
        tick();
        glib::ControlFlow::Continue
    });

    // ---- system status: quick settings ----------------------------------
    let quick = QuickSettings::new(osd, notes, &menu, system_action);
    let end = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let recording = gtk::Button::builder().tooltip_text("Stop Recording").visible(false).css_classes(["panel-button", "screen-recording"]).build();
    end.append(&recording);
    end.append(&quick.tray.widget);
    end.append(&quick.button);

    let bar = gtk::CenterBox::new();
    bar.add_css_class("panel");
    bar.set_start_widget(Some(&activities));
    bar.set_center_widget(Some(&clock_button));
    bar.set_end_widget(Some(&end));
    let motion = Motion::new(&bar);
    window.set_child(Some(&motion));

    let topbar = TopBar { window, activities, motion, quick, clock_button, indicator, bar, recording };
    topbar.set_workspaces(0, 1);
    for button in [&topbar.clock_button, &topbar.quick.button] {
        if let Some(popover) = button.popover() {
            close_on_escape_release(&popover);
        }
    }
    topbar
}

/// Escape closes `popover` when it is let go, not when it is pressed. GTK
/// closes on the press; the release then goes to a surface that is gone, GTK
/// takes the key for held and "repeats" it into the next menu, which closed
/// the moment it opened.
fn close_on_escape_release(popover: &gtk::Popover) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let pressed = Rc::new(Cell::new(false));
    {
        let pressed = pressed.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            pressed.set(true);
            glib::Propagation::Stop
        });
    }
    let menu = popover.downgrade();
    keys.connect_key_released(move |_, key, _, _| {
        if key == gdk::Key::Escape && pressed.replace(false) {
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
        }
    });
    popover.add_controller(keys);
}

fn toggle_menu(button: &gtk::MenuButton) {
    if button.popover().is_some_and(|p| p.is_visible()) {
        button.popdown();
    } else {
        button.popup();
    }
}

fn system_action(action: &str) {
    match action {
        "settings" => match crate::apps::settings() {
            Some(app) => crate::apps::launch(&app),
            None => eprintln!("splash-shell: no Settings app installed"),
        },
        // Ending the logind session returns to the login screen.
        "logout" => crate::logind::terminate_session(),
        "reboot" => crate::logind::power("Reboot"),
        "poweroff" => crate::logind::power("PowerOff"),
        _ => {}
    }
}

/// GNOME's: "Dec 11  21:30", and with the day of the week, seconds, AM and PM.
fn clock_format(on: impl Fn(&str) -> bool, twelve: bool) -> String {
    let day = if on("clock-show-weekday") { "%a " } else { "" };
    let date = if on("clock-show-date") { "%b %-d" } else { "" };
    let seconds = if on("clock-show-seconds") { ":%S" } else { "" };
    let time = if twelve { format!("%-I:%M{seconds} %p") } else { format!("%H:%M{seconds}") };
    let before = format!("{day}{date}");
    if before.is_empty() { time } else { format!("{}  {time}", before.trim_end()) }
}

#[cfg(test)]
mod tests {
    use super::clock_format;

    #[test]
    fn clocks() {
        assert_eq!(clock_format(|k| k == "clock-show-date", false), "%b %-d  %H:%M");
        assert_eq!(clock_format(|_| true, true), "%a %b %-d  %-I:%M:%S %p");
        assert_eq!(clock_format(|k| k == "clock-show-weekday", false), "%a  %H:%M");
        assert_eq!(clock_format(|_| false, false), "%H:%M");
    }
}
