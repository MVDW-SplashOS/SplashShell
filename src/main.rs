//! splash-shell - the SplashOS desktop shell on Wayfire.
//!
//! GNOME-style: a top bar (Activities, clock, system menu) and the
//! Activities overview (search, the windows arranged by Wayfire's scale
//! plugin, the dash, the app grid). Every surface is a libadwaita window on
//! wlr-layer-shell. Wayfire is driven over its IPC socket.
//!
//! One instance per session: `splash-shell --overview` / `--apps` and the
//! media keys (`--volume-up/-down/-mute`, `--brightness-up/-down`; Wayfire
//! key bindings) forward to the running shell.
//!
//! The first start after login (SPLASH_SHELL_INTRO=1, set by
//! splash-session) plays the login animation: the wallpaper zooms in out of
//! black, the top bar slides down and the dash icons fly in from below the
//! screen - the counterpart of the login screen zooming out.
//!
//! The login screen is part of the same binary: `splash-shell --greeter`
//! (run by greetd in cage, see greeter/) and `splash-shell
//! --update-wallpaper` (the image-of-the-day timer).

mod adwx;
mod appgrid;
mod apps;
mod arriving;
mod background;
mod capture;
#[cfg(feature = "coverage")]
mod coverage;
mod ask;
mod desk;
mod copykeys;
mod desktopicons;
mod effects;
mod folders;
mod found;
mod framed;
mod greeter;
mod handles;
#[cfg(test)]
mod hands;
mod iconscript;
mod input;
mod layout;
mod liveicon;
mod logind;
mod media;
mod markup;
mod mixer;
mod motion;
mod newfile;
mod thumbs;
mod notify;
// the same file as in SplashFiles, which uses all of it
#[allow(dead_code)]
mod ops;
mod osd;
mod overview;
mod pictures;
mod qslayout;
mod power;
mod quicksettings;
mod recorder;
mod renderer;
mod screenshot;
mod soundtrack;
mod sources;
mod system;
mod tiling;
mod topbar;
mod tray;
mod wallpaper;
mod wayfire;
mod widgets;
mod windows;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use motion::ease_out_cubic;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const APP_ID: &str = "com.splashos.Shell";

/// Unit tests that change the process environment (GREETD_SOCK, PATH, ...)
/// hold this, so they do not race.
#[cfg(test)]
pub static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const CSS: &str = include_str!("style.css");

/// The running shell. Like GNOME: a background on every monitor, the top
/// bar, the overview and the on-screen display on the primary one (chosen
/// in Settings' Displays page). All of them follow monitors being plugged in, removed
/// and resized.
struct Shell {
    overview: Rc<overview::Overview>,
    quick: Rc<quicksettings::QuickSettings>,
    bar: Rc<topbar::TopBar>,
    osd: Rc<osd::Osd>,
    notes: Rc<notify::Notifications>,
    backgrounds: Rc<background::Backgrounds>,
    widgets: Rc<widgets::Widgets>,
    icons: Rc<desktopicons::DesktopIcons>,
    screenshots: Rc<screenshot::Screenshots>,
    sleeper: Option<Rc<power::Sleeper>>,
    primary: RefCell<gdk::Monitor>,
    /// monitors whose resizing we follow
    watched: RefCell<Vec<glib::WeakRef<gdk::Monitor>>>,
}

impl Shell {
    fn primary(&self) -> gdk::Monitor {
        self.primary.borrow().clone()
    }

    /// Where the overview's workspace card goes on the primary: told to
    /// the splash-overview plugin, or (fallback) the scale margin that
    /// keeps scale's windows inside the card the background draws. Also
    /// points workspace and overview calls at the primary's output.
    fn apply_layout(&self) {
        let primary = self.primary();
        wayfire::set_output(primary.connector().as_deref());
        let g = primary.geometry();
        if let Some(over) = self.backgrounds.over(&primary) {
            self.widgets.attach(&over, g.width(), g.height());
            self.icons.attach(&over, g.width(), g.height());
        }
        if self.overview.uses_plugin() {
            wayfire::overview::set_layout(g.width(), g.height());
        } else {
            wayfire::set_options(serde_json::json!({
                "scale/outer_margin": layout::scale_margin(g.width(), g.height()).to_string(),
            }));
        }
    }

    /// Monitors were plugged in or removed, or another one is the primary.
    fn monitors_changed(self: &Rc<Self>) {
        let monitors = monitors();
        self.backgrounds.sync(&monitors, 1.0);
        self.watch_geometry(&monitors);
        let Some(first) = monitors.first() else { return };
        if *first != self.primary() {
            *self.primary.borrow_mut() = first.clone();
            self.bar.set_monitor(first);
            self.osd.set_monitor(first);
            self.notes.set_monitor(first);
            self.overview.set_monitor(first);
        }
        // the output ids change with the outputs
        self.apply_layout();
    }

    /// Widgets stand still behind a window that fills the primary.
    fn look_for_cover(&self) {
        let (ours, width) = (wayfire::output(), self.primary().geometry().width() as f64);
        let covered = wayfire::list_views().iter().any(|v| v.fills && (ours.is_none() || v.output_id == ours) && (0.0..width).contains(&v.center_x));
        self.widgets.set_covered(covered);
    }

    /// Follow a resize (mode change) of the primary.
    fn watch_geometry(self: &Rc<Self>, monitors: &[gdk::Monitor]) {
        let mut watched = self.watched.borrow_mut();
        watched.retain(|w| w.upgrade().is_some());
        for monitor in monitors {
            if watched.iter().any(|w| w.upgrade().as_ref() == Some(monitor)) {
                continue;
            }
            let weak = Rc::downgrade(self);
            monitor.connect_geometry_notify(move |m| {
                let Some(shell) = weak.upgrade() else { return };
                if *m == shell.primary() {
                    shell.osd.set_monitor(m);
                    shell.overview.set_monitor(m);
                    shell.apply_layout();
                }
            });
            watched.push(monitor.downgrade());
        }
    }
}

/// The monitors, the primary first: the one the splash-displays plugin says,
/// else GDK's first.
fn monitors() -> Vec<gdk::Monitor> {
    let mut all: Vec<gdk::Monitor> = gdk::Display::default()
        .map(|d| d.monitors().iter::<gdk::Monitor>().filter_map(Result::ok).collect())
        .unwrap_or_default();
    if all.len() > 1 {
        if let Some(primary) = wayfire::primary_monitor() {
            // stable: the others keep their order
            all.sort_by_key(|m| m.connector().as_deref() != Some(primary.as_str()));
        }
    }
    all
}

type Deferred = Box<dyn FnOnce()>;

/// Longest the login animation waits for the wallpaper to decode.
const INTRO_WALLPAPER_WAIT: Duration = Duration::from_millis(1500);

thread_local! {
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

fn main() -> glib::ExitCode {
    #[cfg(feature = "coverage")]
    coverage::init();
    match std::env::args().nth(1).as_deref() {
        Some("--greeter") => return greeter::run(),
        Some("--update-wallpaper") => return update_wallpaper(),
        Some("--preview") => return preview(),
        _ => {}
    }
    // icons of apps the Store installs or has offloaded
    arriving::add_folders();
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.connect_command_line(|app, cmdline| {
        let args: Vec<String> = cmdline
            .arguments()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let started = SHELL.with(|s| s.borrow().is_some());
        if !started {
            start(app);
        }
        SHELL.with(|s| {
            if let Some(shell) = s.borrow().as_ref() {
                match args.get(1).map(String::as_str) {
                    Some("--overview") => shell.overview.toggle(),
                    Some("--apps") => shell.overview.toggle_apps(),
                    // touchpad (Wayfire swipe bindings) and keyboard
                    // shortcuts, GNOME's
                    Some("--gesture-up") => shell.overview.gesture_up(),
                    Some("--gesture-down") => shell.overview.gesture_down(),
                    Some("--search") => shell.overview.open_search(),
                    Some("--dash") => {
                        if let Some(n) = args.get(2).and_then(|n| n.parse().ok()) {
                            shell.overview.activate_dash(n);
                        }
                    }
                    Some("--add-widget") => shell.widgets.choose(),
                    Some("--calendar") => shell.bar.toggle_calendar(),
                    // the splash-displays plugin: another primary monitor
                    Some("--displays-changed") => shell.monitors_changed(),
                    Some("--quick-settings") => shell.bar.toggle_quick_settings(),
                    // Print and its friends, GNOME's
                    Some("--screenshot") => shell.screenshots.open(false),
                    Some("--screenshot-screen") => shell.screenshots.everything(),
                    Some("--screenshot-window") => shell.screenshots.window(),
                    Some("--record") => shell.screenshots.open(true),
                    // media keys (Wayfire [command] bindings)
                    Some("--volume-up") => shell.quick.volume_up(),
                    Some("--volume-down") => shell.quick.volume_down(),
                    Some("--volume-mute") => shell.quick.volume_mute(),
                    Some("--brightness-up") => shell.quick.brightness_up(),
                    Some("--brightness-down") => shell.quick.brightness_down(),
                    Some("--power-button") => {
                        if let Some(s) = &shell.sleeper {
                            s.button();
                        }
                    }
                    _ => {}
                }
            }
        });
        0
    });
    app.run()
}

/// `--update-wallpaper`: fetch Bing's image of the day into the cache.
fn update_wallpaper() -> glib::ExitCode {
    match wallpaper::update() {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("splash-shell: wallpaper update failed: {e}");
            glib::ExitCode::FAILURE
        }
    }
}

/// `--preview`: a frame of an app's icon or widget as a picture.
fn preview() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(2).collect();
    match iconscript::render(&args) {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("splash-shell: {e}");
            glib::ExitCode::FAILURE
        }
    }
}

fn start(app: &adw::Application) {
    // keep running without a regular window
    std::mem::forget(app.hold());
    // who its notifications are from
    glib::set_application_name("SplashOS");
    if let Some(bus) = app.dbus_connection() {
        arriving::listen(&bus);
    }

    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferDark);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    let display = gdk::Display::default().expect("display");
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    let monitors = monitors();
    let Some(primary) = monitors.first().cloned() else {
        eprintln!("splash-shell: no monitor");
        return;
    };
    // before anything asks Wayfire about workspaces
    wayfire::set_output(primary.connector().as_deref());

    effects::follow();
    input::follow();
    copykeys::follow();
    windows::follow();
    tiling::follow();
    handles::follow();

    let intro = std::env::var("SPLASH_SHELL_INTRO").is_ok_and(|v| v == "1");
    // apps started from the shell must not inherit it
    std::env::remove_var("SPLASH_SHELL_INTRO");

    let backgrounds = background::Backgrounds::new(app);
    backgrounds.sync(&monitors, if intro { 0.0 } else { 1.0 });

    let osd = osd::Osd::new(app, &primary);
    let notes = notify::Notifications::new(app, &primary);
    let bar = Rc::new(topbar::new(app, &primary, osd.clone(), &notes));
    if intro {
        bar.window.set_opacity(0.0);
    }
    bar.window.present();

    let overview = overview::Overview::new(app, &primary);
    {
        // the frosted backdrop: the app grid's, and the plugin's (a PNG it
        // loads) behind the workspace cards
        let ov = overview.clone();
        backgrounds.connect_blurred(move |texture| {
            ov.set_backdrop(texture);
            let path = wallpaper::backdrop_path();
            match texture.save_to_png(&path) {
                Ok(()) => wayfire::overview::set_backdrop(&path, background::BACKDROP_TINT),
                Err(e) => eprintln!("splash-shell: cannot write {}: {e}", path.display()),
            }
        });
    }
    let screenshots = screenshot::Screenshots::new(app, self::monitors);
    bar.connect_screenshots(&screenshots);
    let shell = Rc::new(Shell {
        sleeper: power::Sleeper::new(),
        overview: overview.clone(),
        quick: bar.quick.clone(),
        bar: bar.clone(),
        osd,
        notes,
        backgrounds: backgrounds.clone(),
        widgets: widgets::Widgets::new(app),
        icons: desktopicons::DesktopIcons::new(),
        screenshots,
        primary: RefCell::new(primary),
        watched: RefCell::default(),
    });
    {
        // the icons make way for the widgets
        let icons = shell.icons.clone();
        shell.widgets.connect_shown(move |blocks| icons.set_widgets(blocks));
        shell.widgets.set_icons(&shell.icons);
    }
    shell.apply_layout();
    shell.watch_geometry(&monitors);
    {
        let weak = Rc::downgrade(&shell);
        display.monitors().connect_items_changed(move |_, _, _, _| {
            if let Some(shell) = weak.upgrade() {
                shell.monitors_changed();
            }
        });
    }
    {
        let ov = overview.clone();
        bar.activities.connect_clicked(move |_| ov.toggle());
    }
    {
        let ov = overview.clone();
        bar.connect_scroll(move |delta| ov.switch_workspace_by(delta));
    }
    let plugin = overview.uses_plugin();

    // a banner that is already there goes over the overview, which comes to
    // the front of its layer with its first frame: after that
    {
        let notes = shell.notes.clone();
        let ov = Rc::downgrade(&overview);
        overview.connect_open(move |open| {
            if !open {
                notes.set_overview(false);
            } else if let Some(ov) = ov.upgrade() {
                let (notes, weak) = (notes.clone(), Rc::downgrade(&ov));
                ov.after_frame(move || notes.set_overview(weak.upgrade().is_some_and(|ov| ov.open.get())));
            }
        });
    }

    // overview open/close: the top bar goes transparent, and the widgets and
    // the icons of the desktop fade out (the cards show windows only);
    // without the plugin the primary's backdrop also turns into the workspace
    // card (in step with scale's own animation)
    {
        let weak = Rc::downgrade(&shell);
        let anim: Rc<RefCell<Option<adw::TimedAnimation>>> = Rc::default();
        let progress = Rc::new(Cell::new(0.0f64));
        overview.connect_open(move |open| {
            let Some(shell) = weak.upgrade() else { return };
            shell.bar.set_overview(open);
            let Some(wall) = shell.backgrounds.wall_for(&shell.primary()) else { return };
            if let Some(a) = anim.borrow_mut().take() {
                a.skip();
            }
            let (w, p, widgets, icons) = (wall.clone(), progress.clone(), shell.widgets.clone(), shell.icons.clone());
            let target = adw::CallbackAnimationTarget::new(move |v| {
                p.set(v);
                if !plugin {
                    w.set_overview(v);
                }
                widgets.set_opacity(1.0 - v.clamp(0.0, 1.0));
                icons.set_opacity(1.0 - v.clamp(0.0, 1.0));
            });
            let a = adw::TimedAnimation::new(&wall, progress.get(), if open { 1.0 } else { 0.0 }, 280, target);
            a.set_easing(adw::Easing::EaseOutCubic);
            a.play();
            *anim.borrow_mut() = Some(a);
        });
    }
    {
        let weak = Rc::downgrade(&shell);
        overview.connect_workspaces(move |ws| {
            let Some(shell) = weak.upgrade() else { return };
            shell.bar.set_workspaces(ws.current, ws.shown);
            if !plugin {
                if let Some(wall) = shell.backgrounds.wall_for(&shell.primary()) {
                    wall.set_peeks(ws.current > 0, ws.current + 1 < ws.shown);
                }
            }
        });
    }
    {
        let ov = overview.clone();
        let weak = Rc::downgrade(&shell);
        shell.look_for_cover();
        wayfire::watch(
            &[
                "plugin-activation-state-changed",
                "view-mapped",
                "view-unmapped",
                "view-app-id-changed",
                "view-focused",
                // keyboard switches (Super+PgUp/Dn) and windows moving: the
                // overview handles these, but they were never subscribed,
                // so its idea of the current workspace went stale
                "wset-workspace-changed",
                "view-workspace-changed",
                // for the widgets
                "view-tiled",
                "view-fullscreen",
                "view-minimized",
            ],
            move |event| {
                ov.on_event(&event);
                windows::on_event(&event);
                let name = event["event"].as_str().unwrap_or_default();
                if matches!(name, "view-focused" | "view-minimized" | "wset-workspace-changed") {
                    handles::windows_changed();
                }
                if matches!(name, "view-mapped" | "view-unmapped" | "view-tiled" | "view-fullscreen" | "view-minimized" | "wset-workspace-changed" | "view-workspace-changed") {
                    if let Some(shell) = weak.upgrade() {
                        shell.look_for_cover();
                    }
                }
            },
        );
    }

    // the login animation starts once the wallpaper is decoded (or after
    // INTRO_WALLPAPER_WAIT), so the image does not pop in halfway
    let intro_once: Rc<Cell<Option<Deferred>>> = Rc::default();
    if intro {
        let (backgrounds, bar, overview) = (backgrounds.clone(), bar.clone(), overview.clone());
        intro_once.set(Some(Box::new(move || play_intro(&backgrounds.surfaces(), &bar, &overview))));
        let i = intro_once.clone();
        glib::timeout_add_local_once(INTRO_WALLPAPER_WAIT, move || {
            if let Some(f) = i.take() {
                f();
            }
        });
    }
    backgrounds.load(move || {
        if let Some(f) = intro_once.take() {
            f();
        }
    });

    SHELL.with(|s| *s.borrow_mut() = Some(shell));
}

/// Login animation: wallpaper out of black with a zoom, top bar slides
/// down, then the overview's dash icons fly in.
fn play_intro(
    backgrounds: &[(gtk::ApplicationWindow, background::Wallpaper)],
    bar: &topbar::TopBar,
    overview: &Rc<overview::Overview>,
) {
    let windows: Vec<(gtk::ApplicationWindow, background::Wallpaper)> = backgrounds.to_vec();
    let bar_window = bar.window.clone();
    let bar_motion = bar.motion.clone();
    let target = adw::CallbackAnimationTarget::new(move |t| {
        let e = ease_out_cubic(t);
        for (window, wall) in &windows {
            window.set_opacity(ease_out_cubic(t * 1.8));
            wall.set_zoom(1.0 + 0.12 * (1.0 - e));
        }
        let b = ease_out_cubic((t - 0.35) / 0.5);
        bar_window.set_opacity(b);
        bar_motion.set(0.0, -34.0 * (1.0 - b as f32), 1.0, 1.0);
    });
    let anim = adw::TimedAnimation::new(&bar.window, 0.0, 1.0, 1400, target);
    anim.set_easing(adw::Easing::Linear);
    anim.play();
    overview.intro(450);
}
