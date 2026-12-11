//! The top bar, GNOME 47 style: the Activities button with the workspace
//! indicator (a pill for the current workspace, dots for the others) on the
//! left, the clock (calendar popover) in the middle, the system status
//! button (quick settings: network, volume, brightness, battery, power) on
//! the right. Opaque on the desktop, transparent over the overview's
//! backdrop.

use crate::adwx::WorkspaceIndicator;
use crate::motion::Motion;
use crate::osd::Osd;
use crate::quicksettings::QuickSettings;
use std::rc::Rc;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

pub struct TopBar {
    pub window: gtk::ApplicationWindow,
    pub activities: gtk::Button,
    pub motion: Motion,
    pub quick: Rc<QuickSettings>,
    indicator: WorkspaceIndicator,
    bar: gtk::CenterBox,
}

impl TopBar {
    /// Show `count` workspaces with `current` highlighted.
    pub fn set_workspaces(&self, current: i64, count: i64) {
        self.indicator.set(current, count);
    }

    pub fn set_overview(&self, open: bool) {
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

pub fn new(app: &adw::Application, monitor: &gdk::Monitor, osd: Rc<Osd>) -> TopBar {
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
    let cal_popover = gtk::Popover::new();
    cal_popover.set_child(Some(&calendar));
    let clock_button = gtk::MenuButton::builder()
        .child(&clock)
        .popover(&cal_popover)
        .build();
    clock_button.add_css_class("panel-button");
    let tick = {
        let clock = clock.clone();
        move || {
            if let Ok(now) = glib::DateTime::now_local() {
                clock.set_text(&now.format("%-d %b  %H:%M").map(|s| s.to_string()).unwrap_or_default());
            }
        }
    };
    tick();
    glib::timeout_add_seconds_local(1, move || {
        tick();
        glib::ControlFlow::Continue
    });

    // ---- system status: quick settings ----------------------------------
    let quick = QuickSettings::new(osd, system_action);

    let bar = gtk::CenterBox::new();
    bar.add_css_class("panel");
    bar.set_start_widget(Some(&activities));
    bar.set_center_widget(Some(&clock_button));
    bar.set_end_widget(Some(&quick.button));
    let motion = Motion::new(&bar);
    window.set_child(Some(&motion));

    let topbar = TopBar { window, activities, motion, quick, indicator, bar };
    topbar.set_workspaces(0, 1);
    topbar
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
