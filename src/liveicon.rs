//! App icons that show the present: the clock's has the time, the
//! calendar's the date.
//!
//! An app asks for it in its desktop file:
//!
//!     X-SplashOS-LiveIcon=clock            (or: calendar)
//!     X-SplashOS-LiveIconFace=com.example.Clock-face
//!
//! The face is an icon in the theme: the app's own icon without the hands or
//! digits, which are drawn here on top of it. Without a face in the theme
//! the app keeps its normal icon. Where things go, in an icon of 128:
//!
//! - clock: the middle of the dial at 64,64; hands for a dial of radius 38;
//! - calendar: the month in the top 32, the day in the 80 below it, both on
//!   an icon from 8 to 120.

use gtk::prelude::*;
use gtk::{cairo, gio, glib, pango};
use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;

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

/// The icon of `app` at `size`, live when the app wants that.
pub fn app_icon(app: &gio::AppInfo, size: i32) -> gtk::Widget {
    let image = gtk::Image::builder().pixel_size(size).build();
    if let Some(icon) = app.icon() {
        image.set_from_gicon(&icon);
    }
    let key = |k: &str| app.downcast_ref::<gio::DesktopAppInfo>().and_then(|a| a.string(k));
    let Some(kind) = key("X-SplashOS-LiveIcon").and_then(|v| Kind::parse(&v)) else { return image.upcast() };
    let Some(face) = key("X-SplashOS-LiveIconFace").filter(|f| gtk::IconTheme::for_display(&image.display()).has_icon(f)) else {
        return image.upcast();
    };
    image.set_icon_name(Some(&face));
    live(&image, kind, size)
}

fn live(image: &gtk::Image, kind: Kind, size: i32) -> gtk::Widget {
    let area = gtk::DrawingArea::builder()
        .content_width(size)
        .content_height(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .can_target(false)
        .build();
    area.set_draw_func(move |_, cr, w, h| {
        if let Ok(now) = glib::DateTime::now_local() {
            kind.draw(cr, w.min(h) as f64, &now);
        }
    });
    let overlay = gtk::Overlay::builder().child(image).build();
    overlay.add_overlay(&area);

    // it only ticks while it can be seen: the overview is open a moment
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let t = timer.clone();
    area.connect_map(move |area| {
        area.queue_draw();
        let shown = Cell::new((-1, -1));
        let weak = area.downgrade();
        let id = glib::timeout_add_seconds_local(1, move || {
            if let (Some(area), Ok(now)) = (weak.upgrade(), glib::DateTime::now_local()) {
                if shown.replace(kind.state(&now)) != kind.state(&now) {
                    area.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
        if let Some(old) = t.replace(Some(id)) {
            old.remove();
        }
    });
    area.connect_unmap(move |_| {
        if let Some(id) = timer.take() {
            id.remove();
        }
    });
    overlay.upcast()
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
    centred(cr, &month, "Cantarell Bold", 19.0, 24.5);
    cr.set_source_rgb(0.086, 0.137, 0.247);
    centred(cr, &t.day_of_month().to_string(), "Cantarell Heavy", 58.0, 80.0);
}

/// The text with the middle of its ink at 64,`y`, at most 100 wide.
fn centred(cr: &cairo::Context, text: &str, font: &str, size: f64, y: f64) {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = pango::FontDescription::from_string(font);
    font.set_absolute_size(size * pango::SCALE as f64);
    layout.set_font_description(Some(&font));
    layout.set_text(text);
    let ink = layout.pixel_extents().0;
    let (w, h) = (ink.width() as f64, ink.height() as f64);
    let scale = (100.0 / w.max(1.0)).min(1.0);
    let _ = cr.save();
    cr.translate(64.0, y);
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
}
