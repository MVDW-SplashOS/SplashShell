//! App icons that show the present: the clock's has the time, the
//! calendar's the date, and any other app's what its script draws.
//!
//! An app gets the clock's or the calendar's from its desktop file:
//!
//!     X-SplashOS-LiveIcon=clock            (or: calendar)
//!     X-SplashOS-LiveIconFace=com.example.Clock-face
//!
//! Any other by shipping a script, see iconscript.rs; a script wins. The
//! widgets on the desktop (widgets.rs) run here as well.
//!
//! The face is the app's own icon without the parts that move, which are
//! drawn on top of it: an icon in the theme, or for a script a picture next
//! to it. Without that face the app keeps its normal icon; a script can do
//! without one and draw everything.
//!
//! Where clock and calendar draw, in an icon of 128:
//!
//! - clock: the middle of the dial at 64,64; hands for a dial of radius 38;
//! - calendar: the month in the top 32, the day in the 80 below it, both on
//!   an icon from 8 to 120.

use crate::iconscript::{self, Action, Frame, Script, Source, Surface, ICON};
use crate::renderer::Renderer;
use gtk::prelude::*;
use gtk::{cairo, gio, glib, pango};
use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Clock,
    Calendar,
}

impl Kind {
    fn parse(value: &str) -> Option<Kind> {
        match value.trim() {
            "clock" => Some(Kind::Clock),
            "calendar" => Some(Kind::Calendar),
            _ => None,
        }
    }

    /// What is on display: drawn again when it changes.
    fn state(self, t: &glib::DateTime) -> (i32, i32) {
        match self {
            Kind::Clock => (t.hour() * 60 + t.minute(), t.second()),
            Kind::Calendar => (t.month(), t.day_of_month()),
        }
    }

    fn draw(self, cr: &cairo::Context, size: f64, t: &glib::DateTime) {
        cr.scale(size / 128.0, size / 128.0);
        match self {
            Kind::Clock => draw_clock(cr, t),
            Kind::Calendar => draw_calendar(cr, t),
        }
    }
}

/// What paints the moving part.
enum Painter {
    /// and its face
    Builtin(Kind, String),
    Script(Source),
}

/// The icon of `app` at `size`, live when the app wants that.
pub fn app_icon(app: &gio::AppInfo, size: i32) -> gtk::Widget {
    if let Some(icon) = crate::arriving::icon(app, size) {
        return icon;
    }
    let image = gtk::Image::builder().pixel_size(size).build();
    if let Some(icon) = app.icon() {
        image.set_from_gicon(&icon);
    }
    let Some(desktop) = app.downcast_ref::<gio::DesktopAppInfo>() else { return image.upcast() };
    if let Some(source) = iconscript::find(desktop) {
        return live(image, app.icon(), Painter::Script(source), size);
    }
    let Some(kind) = desktop.string("X-SplashOS-LiveIcon").and_then(|v| Kind::parse(&v)) else { return image.upcast() };
    match desktop.string("X-SplashOS-LiveIconFace") {
        Some(face) if has_icon(&image, &face) => live(image, app.icon(), Painter::Builtin(kind, face.into()), size),
        _ => image.upcast(),
    }
}

fn has_icon(widget: &impl IsA<gtk::Widget>, name: &str) -> bool {
    gtk::IconTheme::for_display(&widget.display()).has_icon(name)
}

/// What can be pressed in the last frame.
pub type Actions = Rc<RefCell<Vec<Action>>>;

fn area(width: i32, height: i32) -> gtk::DrawingArea {
    gtk::DrawingArea::builder()
        .content_width(width)
        .content_height(height)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .can_target(false)
        .build()
}

fn live(image: gtk::Image, icon: Option<gio::Icon>, painter: Painter, size: i32) -> gtk::Widget {
    let area = area(size, size);
    let overlay = gtk::Overlay::builder().child(&image).build();
    overlay.add_overlay(&area);
    // the face below the drawing, or the app's normal icon alone
    let image = image.downgrade();
    run(&overlay, &area, painter, ICON, Rc::default(), move |live, face| {
        let Some(image) = image.upgrade() else { return };
        match (live, face, &icon) {
            (true, Some(face), _) => image.set_from_gicon(&face),
            (false, _, Some(icon)) => image.set_from_gicon(icon),
            _ => image.clear(),
        }
    });
    overlay.upcast()
}

/// A widget of an app, with its normal icon when the script fails.
/// `scale` makes it larger or smaller than it is drawn for. It stands still while `paused`.
pub fn app_widget(app: &gio::DesktopAppInfo, source: Source, surface: Surface, scale: f64, paused: Rc<Cell<bool>>) -> (gtk::Overlay, Actions) {
    let image = gtk::Image::builder().pixel_size(64).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    if let Some(icon) = app.icon() {
        image.set_from_gicon(&icon);
    }
    let (width, height) = ((surface.width as f64 * scale).round() as i32, (surface.height as f64 * scale).round() as i32);
    let area = area(width, height);
    let overlay = gtk::Overlay::builder().child(&image).overflow(gtk::Overflow::Hidden).css_classes(["desktop-widget"]).build();
    overlay.set_size_request(width, height);
    overlay.add_overlay(&area);
    let image = image.downgrade();
    let actions = run(&overlay, &area, Painter::Script(source), surface, paused, move |live, _| {
        if let Some(image) = image.upgrade() {
            image.set_visible(!live);
        }
    });
    (overlay, actions)
}

/// Keep `area` in `overlay` painted while it can be seen. `set_live` is
/// told whether the painter works, and its face.
fn run(overlay: &gtk::Overlay, area: &gtk::DrawingArea, painter: Painter, surface: Surface, paused: Rc<Cell<bool>>, set_live: impl Fn(bool, Option<gio::Icon>) + 'static) -> Actions {
    let set_live = {
        let area = area.downgrade();
        move |live: bool, face: Option<gio::Icon>| {
            set_live(live, face);
            if let Some(area) = area.upgrade() {
                area.set_visible(live);
            }
        }
    };
    let redraw = {
        let area = area.downgrade();
        move || {
            if let Some(area) = area.upgrade() {
                area.queue_draw();
            }
        }
    };
    if let Painter::Script(source) = &painter {
        source.pictures.connect_ready(redraw.clone());
    }
    let set_live = Rc::new(set_live);
    let painter = Rc::new(painter);
    let actions = Actions::default();
    // the script of this showing, and when that began (None: animations
    // are off, time stands still)
    type Running = (Rc<Script>, Option<Rc<Renderer>>);
    let script: Rc<RefCell<Option<Running>>> = Rc::default();
    let began: Rc<Cell<Option<Instant>>> = Rc::default();
    // frames a second; the script may want another rate with other data
    let rate = Rc::new(Cell::new(1));

    {
        let (painter, script, began, rate, set_live, actions) = (painter.clone(), script.clone(), began.clone(), rate.clone(), set_live.clone(), actions.clone());
        area.set_draw_func(move |area, cr, w, h| {
            let Ok(now) = glib::DateTime::now_local() else { return };
            match &*painter {
                Painter::Builtin(kind, _) => kind.draw(cr, w.min(h) as f64, &now),
                Painter::Script(source) => {
                    let Some((script, renderer)) = script.borrow().clone() else { return };
                    let frame = Frame {
                        surface,
                        scale: (w as f64 / surface.width as f64).min(h as f64 / surface.height as f64),
                        pixels: area.scale_factor() as f64,
                        t: began.get().map_or(0.0, |b| b.elapsed().as_secs_f64()),
                        now: &now,
                        data: source.data(),
                        known: source.known(&script),
                        pictures: Some(source.pictures.clone()),
                        renderer,
                    };
                    let mut drawn = script.draw(cr, frame);
                    if began.get().is_some() {
                        match script.rate(&surface, source.data()) {
                            Ok(fps) => rate.set(fps),
                            Err(e) => drawn = drawn.and(Err(e)),
                        }
                    }
                    if let Err(e) = &drawn {
                        source.give_up(e);
                        // not while drawing
                        let set_live = set_live.clone();
                        glib::idle_add_local_once(move || set_live(false, None));
                    }
                    actions.replace(drawn.unwrap_or_default());
                }
            }
        });
    }

    // it only ticks while it can be seen: the overview is open a moment
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let t = timer.clone();
    let area = area.downgrade();
    let running = script.clone();
    let begin = {
        let painter = painter.clone();
        move |overlay: &gtk::Overlay| {
            if let Some(old) = t.take() {
                old.remove();
            }
            running.take();
            let animate = overlay.settings().is_gtk_enable_animations();
            began.set(animate.then(Instant::now));
            rate.set(1);
            match &*painter {
                Painter::Builtin(_, face) => set_live(true, Some(gio::ThemedIcon::new(face).upcast())),
                Painter::Script(source) => {
                    let mut now = source.script().filter(|s| s.draws(&surface));
                    let face = now.as_ref().filter(|_| surface == ICON).map(|s| source.face(s)).transpose().unwrap_or_else(|e| {
                        source.give_up(&e);
                        now = None;
                        None
                    });
                    set_live(now.is_some(), face.flatten().map(|f| gio::FileIcon::new(&gio::File::for_path(f)).upcast()));
                    let Some(now) = now else { return };
                    if animate {
                        rate.set(now.rate(&surface, source.data()).unwrap_or(1));
                    }
                    let renderer = now.renderer.as_ref().map(|name| Renderer::new(name, redraw.clone()));
                    running.replace(Some((now, renderer)));
                }
            }
            redraw();
            let shown = Cell::new((-1, -1));
            let (weak, painter, paused) = (area.clone(), painter.clone(), paused.clone());
            let tick = move || {
                if let (Some(area), Ok(now)) = (weak.upgrade(), glib::DateTime::now_local()) {
                    if paused.get() {
                        return;
                    }
                    let same = match &*painter {
                        Painter::Builtin(kind, _) => shown.replace(kind.state(&now)) == kind.state(&now),
                        Painter::Script(_) => false,
                    };
                    if !same {
                        area.queue_draw();
                    }
                }
            };
            keep_ticking(t.clone(), rate.clone(), Rc::new(tick));
        }
    };
    let begin = Rc::new(begin);
    let again = begin.clone();
    overlay.connect_map(move |overlay| begin(overlay));
    // an icon is seen for a moment, a widget for days: the app is updated,
    // or somebody is writing the script
    if surface != ICON {
        let weak = overlay.downgrade();
        glib::timeout_add_seconds_local(2, move || {
            let Some(overlay) = weak.upgrade() else { return glib::ControlFlow::Break };
            if let Painter::Script(source) = &*painter {
                if overlay.is_mapped() && source.script_changed() {
                    again(&overlay);
                }
            }
            glib::ControlFlow::Continue
        });
    }
    overlay.connect_unmap(move |_| {
        if let Some(id) = timer.take() {
            id.remove();
        }
        // also ends the app's renderer
        script.take();
    });
    actions
}

/// Call `tick` `rate` times a second, also when that changes, until the
/// source in `timer` is removed.
fn keep_ticking(timer: Rc<RefCell<Option<glib::SourceId>>>, rate: Rc<Cell<u32>>, tick: Rc<dyn Fn()>) {
    let fps = rate.get();
    let slot = timer.clone();
    let step = move || {
        tick();
        if rate.get() == fps {
            return glib::ControlFlow::Continue;
        }
        keep_ticking(slot.clone(), rate.clone(), tick.clone());
        glib::ControlFlow::Break
    };
    let id = match fps {
        1 => glib::timeout_add_seconds_local(1, step),
        _ => glib::timeout_add_local(Duration::from_millis(1000 / fps as u64), step),
    };
    timer.replace(Some(id));
}

/// The angles of the hour, minute and second hands, clockwise from twelve.
fn hands(t: &glib::DateTime) -> [f64; 3] {
    let (h, m, s) = (t.hour() as f64, t.minute() as f64, t.second() as f64);
    [(h % 12.0 + m / 60.0) / 12.0 * TAU, (m + s / 60.0) / 60.0 * TAU, s / 60.0 * TAU]
}

fn draw_clock(cr: &cairo::Context, t: &glib::DateTime) {
    let [hour, minute, second] = hands(t);
    let dark = (0.086, 0.137, 0.247);
    let red = (1.0, 0.365, 0.31);
    cr.set_line_cap(cairo::LineCap::Round);
    for (angle, length, tail, width, (r, g, b)) in [(hour, 19.0, 0.0, 6.0, dark), (minute, 29.0, 0.0, 4.5, dark), (second, 31.0, 7.0, 1.8, red)] {
        let (x, y) = (angle.sin(), -angle.cos());
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(width);
        cr.move_to(64.0 - x * tail, 64.0 - y * tail);
        cr.line_to(64.0 + x * length, 64.0 + y * length);
        let _ = cr.stroke();
    }
    cr.arc(64.0, 64.0, 3.4, 0.0, TAU);
    let _ = cr.fill();
}

fn draw_calendar(cr: &cairo::Context, t: &glib::DateTime) {
    // "dec." in some languages
    let month = t.format("%b").map(|m| m.trim_end_matches('.').to_uppercase()).unwrap_or_default();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    centred(cr, &month, "Cantarell Bold", 19.0, (64.0, 24.5), 100.0);
    cr.set_source_rgb(0.086, 0.137, 0.247);
    centred(cr, &t.day_of_month().to_string(), "Cantarell Heavy", 58.0, (64.0, 80.0), 100.0);
}

/// The text with the middle of its ink at `x`,`y`, at most `most` wide.
pub fn centred(cr: &cairo::Context, text: &str, font: &str, size: f64, (x, y): (f64, f64), most: f64) {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = pango::FontDescription::from_string(font);
    font.set_absolute_size(size * pango::SCALE as f64);
    layout.set_font_description(Some(&font));
    layout.set_text(text);
    let ink = layout.pixel_extents().0;
    let (w, h) = (ink.width() as f64, ink.height() as f64);
    let scale = (most / w.max(1.0)).min(1.0);
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(scale, scale);
    cr.move_to(-w / 2.0 - ink.x() as f64, -h / 2.0 - ink.y() as f64);
    pangocairo::functions::show_layout(cr, &layout);
    let _ = cr.restore();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(month: i32, day: i32, h: i32, m: i32, s: f64) -> glib::DateTime {
        glib::DateTime::new(&glib::TimeZone::utc(), 2026, month, day, h, m, s).unwrap()
    }

    #[test]
    fn hands_point_at_the_time() {
        let turns = |t| hands(&t).map(|a| (a / TAU * 720.0).round() as i32);
        assert_eq!(turns(at(1, 1, 0, 0, 0.0)), [0, 0, 0]);
        // half past three in the afternoon: between 3 and 4
        assert_eq!(turns(at(1, 1, 15, 30, 0.0)), [210, 360, 0]);
        assert_eq!(turns(at(1, 1, 12, 0, 15.0)), [0, 3, 180]);
    }

    #[test]
    fn keys() {
        assert_eq!(Kind::parse("clock"), Some(Kind::Clock));
        assert_eq!(Kind::parse(" calendar "), Some(Kind::Calendar));
        assert_eq!(Kind::parse("weather"), None);
        // the clock moves every second, the calendar once a day
        let (a, b) = (at(12, 12, 8, 0, 0.0), at(12, 12, 8, 0, 1.0));
        assert_ne!(Kind::Clock.state(&a), Kind::Clock.state(&b));
        assert_eq!(Kind::Calendar.state(&a), Kind::Calendar.state(&b));
        assert_ne!(Kind::Calendar.state(&a), Kind::Calendar.state(&at(12, 13, 0, 0, 0.0)));
    }

    /// Ink where it belongs. SPLASH_SHOTS=<dir> keeps the pictures.
    #[test]
    fn drawing_stays_inside_the_icon() {
        for (kind, name, t) in [(Kind::Clock, "clock", at(1, 1, 10, 9, 36.0)), (Kind::Calendar, "calendar", at(9, 28, 0, 0, 0.0)), (Kind::Calendar, "calendar-1", at(5, 1, 0, 0, 0.0))] {
            let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, 128, 128).unwrap();
            {
                let cr = cairo::Context::new(&s).unwrap();
                kind.draw(&cr, 128.0, &t);
            }
            let stride = s.stride() as usize;
            let data = s.data().unwrap().to_vec();
            if let Some(dir) = std::env::var_os("SPLASH_SHOTS") {
                let t = gtk::gdk::MemoryTexture::new(128, 128, gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from(&data), stride);
                t.save_to_png(std::path::Path::new(&dir).join(format!("live-{name}.png"))).unwrap();
            }
            let ink: Vec<(usize, usize)> = (0..128).flat_map(|y| (0..128).map(move |x| (x, y))).filter(|(x, y)| data[y * stride + x * 4 + 3] > 128).collect();
            assert!(ink.len() > 200, "{name}: {}", ink.len());
            assert!(ink.iter().all(|(x, y)| (12..116).contains(x) && (12..116).contains(y)), "{name}");
        }
    }

    /// The widget of a scripted app: live while its script is right, the
    /// normal icon when it is not, live again once it is repaired.
    ///
    ///     env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a cargo test scripted_icon -- --ignored
    #[test]
    #[ignore = "needs a display"]
    fn scripted_icon() {
        let home = std::env::temp_dir().join(format!("splash-scripted-icon-{}", std::process::id()));
        std::env::set_var("XDG_DATA_HOME", &home);
        let file = home.join("splashos/live/org.splashos.Test/main.rhai");
        let write = |text: &str, at| {
            std::fs::write(&file, text).unwrap();
            let f = std::fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(at)).unwrap();
        };
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(home.join("applications")).unwrap();
        std::fs::write(
            home.join("applications/org.splashos.Test.desktop"),
            "[Desktop Entry]\nType=Application\nName=Test\nExec=true\nIcon=image-missing\n",
        )
        .unwrap();
        gtk::init().unwrap();
        let app = gio::DesktopAppInfo::new("org.splashos.Test.desktop").unwrap().upcast::<gio::AppInfo>();
        // without a script
        assert!(app_icon(&app, 96).is::<gtk::Image>());

        write("const API = 1; const FPS = 30; fn icon(c, ctx) { if ctx.t > 0.5 { throw \"late\" } c.fill_circle(64, 64, 50) }", 1);
        let icon = app_icon(&app, 96);
        let image = icon.first_child().and_downcast::<gtk::Image>().unwrap();
        let area = icon.last_child().unwrap();
        let window = gtk::Window::builder().child(&icon).build();
        let run = |ms| {
            let main = glib::MainLoop::new(None, false);
            let m = main.clone();
            glib::timeout_add_local_once(Duration::from_millis(ms), move || m.quit());
            main.run();
        };
        window.present();
        run(250);
        assert!(area.is_visible() && image.storage_type() == gtk::ImageType::Empty);
        run(1000);
        assert!(!area.is_visible() && image.storage_type() == gtk::ImageType::Gicon, "the normal icon is back");
        // shown again: still wrong, then repaired
        for (repaired, live) in [(false, false), (true, true)] {
            window.set_visible(false);
            if repaired {
                write("const API = 1; fn icon(c, ctx) {}", 2);
            }
            run(50);
            window.present();
            run(250);
            assert_eq!(area.is_visible(), live);
        }
        std::fs::remove_dir_all(&home).unwrap();
    }
}
