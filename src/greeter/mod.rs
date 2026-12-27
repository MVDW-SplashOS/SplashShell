//! `splash-shell --greeter` - the SplashOS login screen.
//!
//! The same binary as the desktop shell, run by greetd inside cage as the
//! greeter user. Wayland only; it starts the SplashOS desktop. Modelled on
//! the macOS login window: Bing's image of the day as the background, a
//! large clock, the users as avatars, a pill password field that shakes on
//! a wrong password, and Sleep / Restart / Shut Down at the bottom.
//!
//! Its first frame is the boot screen's last picture (logo + completed
//! progress bar, pixel identical), which then dissolves into the login
//! screen, so booting flows straight into it.
//!
//! `splash-shell --update-wallpaper` refreshes the cached background
//! (systemd timer). Development: SPLASH_GREETER_DEMO=1 runs windowed
//! without greetd (password "splash"); SPLASH_GREETER_LOGO and
//! SPLASH_GREETER_WALLPAPER_DIR override the asset paths.

mod backdrop;
mod bootpicture;
mod greetd;
mod users;

use crate::logind;
use crate::motion::{ease_out_cubic, phase, smoothstep};
use crate::wallpaper;
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const APP_ID: &str = "com.splashos.Greeter";

/// The SplashOS desktop session (Wayfire + splash-shell).
const SESSION_CMD: &[&str] = &["/usr/bin/splash-session"];
const SESSION_ENV: &[&str] = &[
    "XDG_SESSION_TYPE=wayland",
    "XDG_CURRENT_DESKTOP=SplashOS",
    "XDG_SESSION_DESKTOP=splashos",
    "DESKTOP_SESSION=splashos",
];

/// Boot picture -> login screen.
const HOLD_MS: u64 = 250; // keep the boot picture up this long at least
const WALLPAPER_WAIT_MS: u64 = 1500; // longest wait for the image to decode
const INTRO_MS: u32 = 1700;
const AVATAR_SIZE: i32 = 96;

// The look of the login screen comes from SplashAdwaita, the SplashOS
// libadwaita (window.greeter in src/stylesheet/widgets/_splashos.scss
// there). Only what the boot handover needs is kept here, so the first
// frames stay black even on a stock libadwaita.
const CSS: &str = "
window.greeter { background-color: black; }
.curtain { background-color: black; }
";

fn demo() -> bool {
    std::env::var("SPLASH_GREETER_DEMO").is_ok_and(|v| v == "1")
}

/// The login screen has no desktop portal: its session never reaches
/// graphical-session.target, which the portal needs, and D-Bus does not say
/// so. GTK and libadwaita would each wait 25 seconds for an answer before the
/// first frame, a black screen after logging out. Before GTK starts.
fn without_portals() {
    let debug = std::env::var("GDK_DEBUG").unwrap_or_default();
    std::env::set_var("GDK_DEBUG", format!("{debug} no-portals").trim_start());
    std::env::set_var("ADW_DISABLE_PORTAL", "1");
}

/// `--greeter`: the login screen.
pub fn run() -> glib::ExitCode {
    without_portals();
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_ui);
    app.run_with_args::<&str>(&[])
}

/// Widgets the login flow updates.
struct Ui {
    app: adw::Application,
    window: adw::ApplicationWindow,
    pages: gtk::Stack,
    selected_avatar: adw::Avatar,
    selected_name: gtk::Label,
    entry: gtk::PasswordEntry,
    go: gtk::Stack,
    hint: gtk::Label,
    form: gtk::Box,
    back: gtk::Button,
    curtain: gtk::Box,
    wall: backdrop::Backdrop,
    /// keeps watching for a new image of the day
    wallpaper_watch: RefCell<Option<gio::FileMonitor>>,
    ui_layer: gtk::Overlay,
    user: RefCell<Option<users::User>>,
    busy: Cell<bool>,
    /// the login that waits for a finger, or did
    finger: RefCell<Option<Arc<greetd::Finger>>>,
}

fn build_ui(app: &adw::Application) {
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Login")
        .default_width(1280)
        .default_height(800)
        .build();
    window.add_css_class("greeter");

    // ---- background -------------------------------------------------------
    let fallback = gtk::Box::new(gtk::Orientation::Vertical, 0);
    fallback.add_css_class("wallpaper-fallback");
    let wall = backdrop::Backdrop::default();
    wall.set_hexpand(true);
    wall.set_vexpand(true);
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("scrim");

    // ---- clock ------------------------------------------------------------
    let date = gtk::Label::new(None);
    date.add_css_class("clock-date");
    let time = gtk::Label::new(None);
    time.add_css_class("clock-time");
    let clock = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Start)
        .margin_top(64)
        .build();
    clock.append(&date);
    clock.append(&time);
    let tick = {
        let (date, time) = (date.clone(), time.clone());
        move || {
            if let Ok(now) = glib::DateTime::now_local() {
                date.set_text(&now.format("%A %-d %B").map(|s| s.to_string()).unwrap_or_default());
                time.set_text(&now.format("%H:%M").map(|s| s.to_string()).unwrap_or_default());
            }
        }
    };
    tick();
    glib::timeout_add_seconds_local(1, move || {
        tick();
        glib::ControlFlow::Continue
    });

    // ---- users ------------------------------------------------------------
    let users = users::list();

    let tiles = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(24)
        .halign(gtk::Align::Center)
        .build();

    let selected_avatar = adw::Avatar::new(AVATAR_SIZE, None, true);
    let selected_name = gtk::Label::new(None);
    selected_name.add_css_class("user-name");

    let entry = gtk::PasswordEntry::builder()
        .placeholder_text("Enter Password")
        .hexpand(true)
        .build();
    let go_button = gtk::Button::from_icon_name("go-next-symbolic");
    go_button.add_css_class("pill-button");
    go_button.set_valign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_valign(gtk::Align::Center);
    let go = gtk::Stack::new();
    go.set_transition_type(gtk::StackTransitionType::Crossfade);
    go.add_named(&go_button, Some("go"));
    go.add_named(&spinner, Some("busy"));
    let pill = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    pill.add_css_class("pill");
    pill.set_width_request(240);
    pill.append(&entry);
    pill.append(&go);

    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.add_css_class("back-button");
    back.set_valign(gtk::Align::Center);
    back.set_tooltip_text(Some("Other users"));
    // symmetric spacer so the pill stays centered when "back" shows
    let back_twin = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    back_twin.set_size_request(26, 26);
    let pill_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    pill_row.set_halign(gtk::Align::Center);
    pill_row.append(&back);
    pill_row.append(&pill);
    pill_row.append(&back_twin);

    let hint = gtk::Label::new(None);
    hint.add_css_class("login-hint");

    let form = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();
    form.append(&selected_avatar);
    form.append(&selected_name);
    form.append(&pill_row);
    form.append(&hint);

    let pages = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(250)
        .valign(gtk::Align::End)
        .vhomogeneous(false)
        .build();
    pages.add_named(&tiles, Some("users"));
    pages.add_named(&form, Some("password"));

    // ---- power ------------------------------------------------------------
    let power = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(36)
        .halign(gtk::Align::Center)
        .build();
    for (label, icon, method) in [
        ("Sleep", "weather-clear-night-symbolic", "Suspend"),
        ("Restart", "system-reboot-symbolic", "Reboot"),
        ("Shut Down", "system-shutdown-symbolic", "PowerOff"),
    ] {
        let button = gtk::Button::from_icon_name(icon);
        button.add_css_class("power-button");
        button.set_halign(gtk::Align::Center);
        button.connect_clicked(move |_| power_action(method));
        let caption = gtk::Label::new(Some(label));
        caption.add_css_class("power-label");
        let item = gtk::Box::new(gtk::Orientation::Vertical, 6);
        item.append(&button);
        item.append(&caption);
        power.append(&item);
    }

    let credit = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .valign(gtk::Align::End)
        .margin_start(18)
        .margin_bottom(14)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(70)
        .build();
    credit.add_css_class("credit");
    let set_credit = {
        let credit = credit.clone();
        move || match wallpaper::load_meta() {
            Some(m) => credit.set_text(&format!("{} — {}", m.title, m.copyright)),
            None => credit.set_text(""),
        }
    };

    // ---- layout -----------------------------------------------------------
    let bottom = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(56)
        .valign(gtk::Align::End)
        .margin_bottom(40)
        .build();
    bottom.append(&pages);
    bottom.append(&power);

    let ui_layer = gtk::Overlay::new();
    ui_layer.set_child(Some(&clock));
    ui_layer.add_overlay(&bottom);
    ui_layer.add_overlay(&credit);
    ui_layer.set_opacity(0.0);

    // boot picture: the first frame, dissolved away by the intro
    let logo_path = std::env::var("SPLASH_GREETER_LOGO")
        .unwrap_or_else(|_| bootpicture::LOGO_PATH.to_string());
    let logo = bootpicture::Logo::load(&logo_path).map(Rc::new);
    let boot = boot_picture_layer(logo);

    let curtain = gtk::Box::new(gtk::Orientation::Vertical, 0);
    curtain.add_css_class("curtain");
    curtain.set_opacity(0.0);
    curtain.set_can_target(false);

    let root = gtk::Overlay::new();
    root.set_child(Some(&fallback));
    root.add_overlay(&wall);
    root.add_overlay(&scrim);
    root.add_overlay(&ui_layer);
    root.add_overlay(&boot);
    root.add_overlay(&curtain);
    window.set_content(Some(&root));

    let ui = Rc::new(Ui {
        app: app.clone(),
        window: window.clone(),
        pages: pages.clone(),
        selected_avatar,
        selected_name,
        entry: entry.clone(),
        go: go.clone(),
        hint: hint.clone(),
        form: form.clone(),
        back: back.clone(),
        curtain: curtain.clone(),
        wall: wall.clone(),
        ui_layer: ui_layer.clone(),
        wallpaper_watch: RefCell::new(None),
        user: RefCell::new(None),
        busy: Cell::new(false),
        finger: RefCell::default(),
    });

    // user tiles (several users) or straight to the password (one user)
    let many = users.len() > 1;
    back.set_visible(many);
    back_twin.set_visible(many);
    for user in users {
        let avatar = avatar_for(&user);
        let name = gtk::Label::new(Some(&user.display));
        name.add_css_class("user-name");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.append(&avatar);
        content.append(&name);
        let tile = gtk::Button::builder().child(&content).build();
        tile.add_css_class("user-tile");
        let user = Rc::new(user);
        {
            let (ui, user) = (ui.clone(), user.clone());
            tile.connect_clicked(move |_| select_user(&ui, (*user).clone()));
        }
        if !many {
            select_user(&ui, (*user).clone());
        }
        tiles.append(&tile);
    }
    if tiles.first_child().is_none() {
        let none = gtk::Label::new(Some("No user accounts"));
        none.add_css_class("user-name");
        tiles.append(&none);
    }

    {
        let ui = ui.clone();
        back.connect_clicked(move |_| show_users(&ui));
    }
    {
        let ui = ui.clone();
        entry.connect_activate(move |_| login(&ui));
    }
    {
        let ui = ui.clone();
        go_button.connect_clicked(move |_| login(&ui));
    }
    {
        // Escape: back to the user list
        let ui_k = ui.clone();
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape && many && !ui_k.busy.get() {
                show_users(&ui_k);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);
    }

    // ---- intro: boot picture -> login screen --------------------------------
    {
        let (wall, ui_layer, boot, entry, set_credit) = (
            wall.clone(),
            ui_layer.clone(),
            boot.clone(),
            entry.clone(),
            set_credit.clone(),
        );
        let window_c = window.clone();
        let bottom_c = bottom.clone();
        window.connect_map(move |_| {
            let (wall, ui_layer, boot, entry, set_credit, window_c, bottom_c) = (
                wall.clone(),
                ui_layer.clone(),
                boot.clone(),
                entry.clone(),
                set_credit.clone(),
                window_c.clone(),
                bottom_c.clone(),
            );
            glib::spawn_future_local(async move {
                // decode the cached wallpaper while the boot picture holds
                let started = std::time::Instant::now();
                let texture = {
                    let load = wallpaper::load();
                    let timeout = glib::timeout_future(std::time::Duration::from_millis(WALLPAPER_WAIT_MS));
                    futures_select(load, timeout).await
                };
                if let Some(texture) = texture {
                    wall.set_texture(texture);
                    set_credit();
                }
                let held = started.elapsed().as_millis() as u64;
                if held < HOLD_MS {
                    glib::timeout_future(std::time::Duration::from_millis(HOLD_MS - held)).await;
                }

                let target = adw::CallbackAnimationTarget::new(move |v| {
                    // boot picture dissolves, the wallpaper settles from a
                    // slight zoom, then clock and users drift into place
                    boot.set_opacity(1.0 - phase(v, 0.0, 0.42));
                    wall.set_zoom(1.0 + 0.06 * (1.0 - ease_out_cubic(v)));
                    let a = phase(v, 0.22, 0.75);
                    ui_layer.set_opacity(a);
                    // clock drifts down, users drift up (margins >= 0)
                    ui_layer.set_margin_top((14.0 * (1.0 - a)) as i32);
                    bottom_c.set_margin_bottom(40 - (14.0 * (1.0 - a)) as i32);
                    if v >= 1.0 {
                        boot.set_visible(false);
                    }
                });
                let anim = adw::TimedAnimation::new(&window_c, 0.0, 1.0, INTRO_MS, target);
                anim.set_easing(adw::Easing::Linear);
                anim.play();
                entry.grab_focus();
            });
        });
    }

    // a new image of the day while the login screen is up: crossfade to it
    *ui.wallpaper_watch.borrow_mut() = wallpaper::watch({
        let (wall, window) = (wall.clone(), window.clone());
        move || {
            let (wall, window, set_credit) = (wall.clone(), window.clone(), set_credit.clone());
            glib::spawn_future_local(async move {
                let Some(texture) = wallpaper::load().await else { return };
                wall.set_texture(texture);
                set_credit();
                let w = wall.clone();
                let target = adw::CallbackAnimationTarget::new(move |v| w.set_mix(v));
                let anim = adw::TimedAnimation::new(&window, 0.0, 1.0, 1200, target);
                anim.set_easing(adw::Easing::EaseInOutCubic);
                anim.play();
            });
        }
    });

    if !demo() {
        window.fullscreen();
    }
    window.present();
}

/// First of two futures to finish (the wallpaper load, or the timeout).
async fn futures_select(
    load: impl std::future::Future<Output = Option<gdk::Texture>>,
    timeout: impl std::future::Future<Output = ()>,
) -> Option<gdk::Texture> {
    use std::pin::pin;
    use std::task::Poll;
    let mut load = pin!(load);
    let mut timeout = pin!(timeout);
    std::future::poll_fn(move |cx| {
        if let Poll::Ready(t) = load.as_mut().poll(cx) {
            return Poll::Ready(t);
        }
        if timeout.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

fn avatar_for(user: &users::User) -> adw::Avatar {
    let avatar = adw::Avatar::new(AVATAR_SIZE, Some(&user.display), true);
    set_avatar_image(&avatar, user);
    avatar
}

fn set_avatar_image(avatar: &adw::Avatar, user: &users::User) {
    let image = user
        .icon
        .as_ref()
        .and_then(|p| gdk::Texture::from_filename(p).ok());
    avatar.set_custom_image(image.as_ref());
}

fn select_user(ui: &Rc<Ui>, user: users::User) {
    ui.selected_avatar.set_text(Some(&user.display));
    set_avatar_image(&ui.selected_avatar, &user);
    ui.selected_name.set_text(&user.display);
    *ui.user.borrow_mut() = Some(user);
    ui.hint.set_text("");
    ui.entry.set_text("");
    ui.pages.set_visible_child_name("password");
    ui.entry.grab_focus();
    wait_for_finger(ui, 0);
}

fn show_users(ui: &Rc<Ui>) {
    ui.entry.set_text("");
    ui.hint.set_text("");
    ui.pages.set_visible_child_name("users");
    if let Some(finger) = ui.finger.borrow().clone() {
        gio::spawn_blocking(move || finger.stop());
    }
}

/// What the desktop session is started with.
fn session() -> (Vec<String>, Vec<String>) {
    let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
    (strings(SESSION_CMD), strings(SESSION_ENV))
}

/// Log the selected user in when they touch the fingerprint reader, next to
/// the password field. Nothing shows without a reader or a known finger.
/// `tries`: how often there was nothing to wait for, just after booting.
fn wait_for_finger(ui: &Rc<Ui>, tries: u32) {
    if demo() {
        return;
    }
    let Some(username) = ui.user.borrow().as_ref().map(|u| u.name.clone()) else {
        return;
    };
    let finger = Arc::new(greetd::Finger::default());
    let before = ui.finger.replace(Some(finger.clone()));
    let started = Instant::now();
    let tell = {
        let (hint, finger) = (glib::SendWeakRef::from(ui.hint.downgrade()), finger.clone());
        move |bad: bool, text: String| {
            let (hint, finger) = (hint.clone(), finger.clone());
            glib::idle_add_once(move || {
                let Some(hint) = hint.upgrade().filter(|_| !finger.stopped()) else { return };
                if bad {
                    let same = text == "Failed to match fingerprint"; // (PAM's words)
                    hint.set_text(if same { "Fingerprint not recognized" } else { &text });
                } else if hint.text().is_empty() {
                    // (an error stays, PAM asks again right after it)
                    let how = if text.starts_with("Swipe") { "swipe your finger across" } else { "touch" };
                    hint.set_text(&format!("Or {how} the fingerprint reader"));
                }
            });
        }
    };
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let result = {
            let finger = finger.clone();
            gio::spawn_blocking(move || {
                let (cmd, env) = session();
                finger.wait(before.as_deref(), &username, &cmd, &env, tell)
            })
            .await
            .unwrap_or_else(|_| Err(greetd::LoginError::Other("fingerprint thread died".into())))
        };
        let error = match result {
            Ok(()) => {
                set_busy(&ui, true);
                return fade_out_and_quit(&ui);
            }
            Err(_) if finger.stopped() => return,
            Err(greetd::LoginError::Auth(e) | greetd::LoginError::Other(e)) => e,
        };
        eprintln!("splash-shell --greeter: no login by fingerprint: {error}");
        set_busy(&ui, false);
        ui.hint.set_text("");
        if error.contains("MAXTRIES") {
            // until the password was tried
            ui.hint.set_text("Fingerprint not recognized. Use your password.");
            return;
        }
        // it waited, and for example the computer slept: go on. Otherwise
        // there is no reader, or only a bit later
        let waited = started.elapsed() >= Duration::from_secs(3);
        if waited || tries < 2 {
            glib::timeout_future(Duration::from_secs(if waited { 1 } else { 5 })).await;
            let current = ui.finger.borrow().as_ref().is_some_and(|f| Arc::ptr_eq(f, &finger));
            if current && !finger.stopped() && !ui.busy.get() {
                wait_for_finger(&ui, if waited { 0 } else { tries + 1 });
            }
        }
    });
}

fn set_busy(ui: &Ui, busy: bool) {
    ui.busy.set(busy);
    ui.entry.set_sensitive(!busy);
    ui.back.set_sensitive(!busy);
    ui.go.set_visible_child_name(if busy { "busy" } else { "go" });
    if let Some(spinner) = ui.go.child_by_name("busy").and_downcast::<gtk::Spinner>() {
        spinner.set_spinning(busy);
    }
}

fn login(ui: &Rc<Ui>) {
    if ui.busy.get() {
        return;
    }
    let Some(username) = ui.user.borrow().as_ref().map(|u| u.name.clone()) else {
        return;
    };
    let password = ui.entry.text().to_string();
    set_busy(ui, true);
    ui.hint.set_text("");

    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let result = if demo() {
            glib::timeout_future(std::time::Duration::from_millis(600)).await;
            if password == "splash" {
                Ok(())
            } else {
                Err(greetd::LoginError::Auth("demo".into()))
            }
        } else {
            let finger = ui.finger.borrow().clone();
            let login = gio::spawn_blocking(move || {
                if finger.is_some_and(|f| !f.stop()) {
                    return None;
                }
                let (cmd, env) = session();
                Some(greetd::login(&username, &password, &cmd, &env))
            });
            match login.await {
                Ok(Some(result)) => result,
                // a finger was faster; that login finishes by itself
                Ok(None) => return,
                Err(_) => Err(greetd::LoginError::Other("login thread died".into())),
            }
        };
        match result {
            Ok(()) => fade_out_and_quit(&ui),
            Err(e) => {
                set_busy(&ui, false);
                match &e {
                    greetd::LoginError::Auth(msg) => {
                        eprintln!("splash-shell --greeter: authentication failed: {msg}");
                        ui.hint.set_text("");
                        shake(&ui);
                    }
                    greetd::LoginError::Other(msg) => {
                        eprintln!("splash-shell --greeter: login failed: {msg}");
                        ui.hint.set_text("Login failed. Try again.");
                    }
                }
                ui.entry.set_text("");
                ui.entry.grab_focus();
                wait_for_finger(&ui, 2);
            }
        }
    });
}

/// The macOS "wrong password" shake: a short damped horizontal wobble.
fn shake(ui: &Rc<Ui>) {
    let form = ui.form.clone();
    let target = adw::CallbackAnimationTarget::new(move |v| {
        let dx = (v * std::f64::consts::PI * 8.0).sin() * 14.0 * (1.0 - v);
        let dx = dx.round() as i32;
        // shift without changing the width: margin on one side only
        form.set_margin_start(dx.max(0) * 2);
        form.set_margin_end((-dx).max(0) * 2);
    });
    let anim = adw::TimedAnimation::new(&ui.window, 0.0, 1.0, 520, target);
    anim.set_easing(adw::Easing::Linear);
    anim.play();
}

/// Successful login, the macOS way: the login screen zooms out - the
/// form fades, the wallpaper shrinks away into black - then the greeter
/// exits and greetd starts the desktop, which zooms back in from black.
fn fade_out_and_quit(ui: &Rc<Ui>) {
    let (curtain, wall, ui_layer) = (ui.curtain.clone(), ui.wall.clone(), ui.ui_layer.clone());
    let target = adw::CallbackAnimationTarget::new(move |v| {
        ui_layer.set_opacity(1.0 - phase(v, 0.0, 0.3));
        wall.set_zoom(1.0 - 0.18 * smoothstep(v));
        curtain.set_opacity(phase(v, 0.35, 1.0));
    });
    let anim = adw::TimedAnimation::new(&ui.window, 0.0, 1.0, 750, target);
    anim.set_easing(adw::Easing::Linear);
    let app = ui.app.clone();
    anim.connect_done(move |_| {
        if demo() {
            println!("demo: login ok, would start {SESSION_CMD:?}");
        }
        app.quit();
    });
    anim.play();
}

/// The boot screen's last picture (logo + completed bar) on black.
fn boot_picture_layer(logo: Option<Rc<bootpicture::Logo>>) -> gtk::DrawingArea {
    let picture: Rc<RefCell<Option<(i32, i32, bootpicture::Picture)>>> = Rc::default();
    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_can_target(false);
    area.set_draw_func(move |area, cr, w, h| {
        cr.set_source_rgb(0.0, 0.0, 0.0);
        let _ = cr.paint();
        let Some(logo) = logo.as_ref() else { return };
        // device pixels, so the logo lands on exact pixels
        let s = area.scale_factor().max(1);
        let (dw, dh) = (w * s, h * s);
        let mut cache = picture.borrow_mut();
        if !matches!(&*cache, Some((cw, ch, _)) if *cw == dw && *ch == dh) {
            *cache = Some((dw, dh, bootpicture::Picture::new(logo, dw as u32, dh as u32)));
        }
        let (_, _, pic) = cache.as_ref().unwrap();
        cr.save().ok();
        cr.scale(1.0 / s as f64, 1.0 / s as f64);
        pic.draw(cr, 1.0);
        cr.restore().ok();
    });
    area
}

/// Sleep / restart / power off through logind (allowed for the active
/// local session by the default polkit policy).
fn power_action(method: &'static str) {
    if demo() {
        println!("demo: would call logind {method}");
        return;
    }
    logind::power(method);
}
