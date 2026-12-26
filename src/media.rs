//! What is playing, in the quick settings: a card for every media player
//! (MPRIS: music and video apps, browsers) with the cover, the buttons and
//! the position. The card takes the colour of the cover.

use crate::sources;
use gtk::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib, pango};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::rc::Rc;
use std::time::Duration;

const PREFIX: &str = "org.mpris.MediaPlayer2";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const COVER: i32 = 56;
const COVER_BYTES: usize = 8 << 20;

pub struct Media {
    /// hidden without players
    pub widget: gtk::Box,
    pages: adw::Carousel,
    players: RefCell<HashMap<String, Rc<Player>>>,
}

struct Player {
    proxy: gio::DBusProxy,
    card: gtk::Box,
    cover: gtk::Image,
    title: gtk::Label,
    artist: gtk::Label,
    previous: gtk::Button,
    play: gtk::Button,
    next: gtk::Button,
    position: gtk::Scale,
    times: gtk::Label,
    /// behind it, in the colour of the cover
    tint: gtk::CssProvider,
    art: RefCell<String>,
    app: RefCell<Option<gio::DesktopAppInfo>>,
    seeking: RefCell<Option<glib::SourceId>>,
    clock: RefCell<Option<glib::SourceId>>,
}

impl Media {
    pub fn new() -> Rc<Media> {
        let pages = adw::Carousel::builder().spacing(12).allow_scroll_wheel(true).build();
        let dots = adw::CarouselIndicatorDots::builder().carousel(&pages).visible(false).css_classes(["media-dots"]).build();
        pages.connect_n_pages_notify({
            let dots = dots.clone();
            move |p| dots.set_visible(p.n_pages() > 1)
        });
        let widget = gtk::Box::builder().orientation(gtk::Orientation::Vertical).visible(false).build();
        widget.append(&pages);
        widget.append(&dots);
        let m = Rc::new(Media { widget, pages, players: RefCell::default() });
        let weak = Rc::downgrade(&m);
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |r| {
            if let (Ok(bus), Some(m)) = (r, weak.upgrade()) {
                m.watch(&bus);
            }
        });
        m
    }

    fn watch(self: &Rc<Self>, bus: &gio::DBusConnection) {
        const DBUS: &str = "org.freedesktop.DBus";
        let weak = Rc::downgrade(self);
        bus.signal_subscribe(Some(DBUS), Some(DBUS), Some("NameOwnerChanged"), Some("/org/freedesktop/DBus"), Some(PREFIX), gio::DBusSignalFlags::MATCH_ARG0_NAMESPACE, move |bus, _, _, _, _, args| {
            if let (Some(m), Some((name, _, new))) = (weak.upgrade(), args.get::<(String, String, String)>()) {
                m.remove(&name);
                if !new.is_empty() {
                    m.add(bus, &name);
                }
            }
        });
        let (weak, b) = (Rc::downgrade(self), bus.clone());
        bus.call(Some(DBUS), "/org/freedesktop/DBus", DBUS, "ListNames", None, None, gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, move |r| {
            let (Some(m), Ok(r)) = (weak.upgrade(), r) else { return };
            for name in r.child_value(0).get::<Vec<String>>().unwrap_or_default().iter().filter(|n| n.starts_with(&format!("{PREFIX}."))) {
                m.add(&b, name);
            }
        });
    }

    fn add(self: &Rc<Self>, bus: &gio::DBusConnection, name: &str) {
        let (weak, n) = (Rc::downgrade(self), name.to_string());
        gio::DBusProxy::new(bus, gio::DBusProxyFlags::DO_NOT_AUTO_START | gio::DBusProxyFlags::GET_INVALIDATED_PROPERTIES, None, Some(name), PATH, PLAYER, gio::Cancellable::NONE, move |r| {
            let (Some(m), Ok(proxy)) = (weak.upgrade(), r) else { return };
            // gone again, or there already
            if proxy.name_owner().is_none() || m.players.borrow().contains_key(&n) {
                return;
            }
            let p = Player::new(proxy);
            let (w, player) = (Rc::downgrade(&m), Rc::downgrade(&p));
            p.proxy.connect_local("g-properties-changed", false, move |_| {
                if let (Some(m), Some(p)) = (w.upgrade(), player.upgrade()) {
                    p.show();
                    m.arrange();
                }
                None
            });
            m.players.borrow_mut().insert(n, p.clone());
            p.show();
            m.arrange();
        });
    }

    fn remove(&self, name: &str) {
        let Some(p) = self.players.borrow_mut().remove(name) else { return };
        p.stop_clock();
        if p.card.parent().is_some() {
            self.pages.remove(&p.card);
        }
        self.arrange();
    }

    /// Players without anything to play are not there; a playing one is first.
    fn arrange(&self) {
        for p in self.players.borrow().values() {
            let playing = p.status() == "Playing";
            match (p.is_useful(), p.card.parent().is_some()) {
                (true, false) if playing => self.pages.prepend(&p.card),
                (true, false) => self.pages.append(&p.card),
                (false, true) => self.pages.remove(&p.card),
                (true, true) if playing && !self.widget.is_mapped() && self.pages.nth_page(0) != *p.card.upcast_ref::<gtk::Widget>() => self.pages.reorder(&p.card, 0),
                _ => {}
            }
        }
        self.widget.set_visible(self.pages.n_pages() > 0);
        // for widgets: what plays, or else what could
        let players = self.players.borrow();
        let first = players.values().filter(|p| p.is_useful()).max_by_key(|p| p.status() == "Playing");
        sources::publish("media", first.map_or(Value::Null, |p| {
            let (t, app) = (p.track(), p.app.borrow().as_ref().map(|a| a.display_name().to_string()));
            json!({ "title": t.title, "artist": t.artist, "playing": p.status() == "Playing", "app": app })
        }));
    }
}

impl Player {
    fn new(proxy: gio::DBusProxy) -> Rc<Player> {
        let cover = gtk::Image::builder().pixel_size(COVER).overflow(gtk::Overflow::Hidden).css_classes(["media-cover"]).build();
        let line = |classes: &[&str]| gtk::Label::builder().xalign(0.0).max_width_chars(1).hexpand(true).ellipsize(pango::EllipsizeMode::End).css_classes(classes).build();
        let (title, artist) = (line(&["heading"]), line(&[]));
        let texts = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).valign(gtk::Align::Center).build();
        texts.append(&title);
        texts.append(&artist);
        let button = |icon: &str, tip: &str| gtk::Button::builder().icon_name(icon).tooltip_text(tip).valign(gtk::Align::Center).css_classes(["circular", "flat"]).build();
        let (previous, play, next) = (button("media-skip-backward-symbolic", "Previous"), button("media-playback-start-symbolic", "Play"), button("media-skip-forward-symbolic", "Next"));
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        top.append(&cover);
        top.append(&texts);
        for b in [&previous, &play, &next] {
            top.append(b);
        }
        let position = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
        position.set_hexpand(true);
        let times = gtk::Label::builder().css_classes(["caption", "dim-label", "numeric"]).build();
        let bottom = gtk::Box::builder().spacing(6).css_classes(["slider-row", "media-position"]).build();
        bottom.append(&position);
        bottom.append(&times);
        position.bind_property("visible", &bottom, "visible").sync_create().build();
        let card = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).css_classes(["glass-card", "media"]).build();
        card.append(&top);
        card.append(&bottom);
        let tint = gtk::CssProvider::new();
        // of this one widget only
        #[allow(deprecated)]
        card.style_context().add_provider(&tint, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);

        let p = Rc::new(Player {
            proxy, card, cover, title, artist, previous, play, next, position, times, tint, art: RefCell::default(), app: RefCell::default(), seeking: RefCell::default(), clock: RefCell::default(),
        });
        for (b, method) in [(&p.previous, "Previous"), (&p.play, "PlayPause"), (&p.next, "Next")] {
            let weak = Rc::downgrade(&p);
            b.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.proxy.call(method, None, gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, |_| {});
                }
            });
        }
        // only the user: not set_value
        let weak = Rc::downgrade(&p);
        p.position.connect_change_value(move |_, _, v| {
            if let Some(p) = weak.upgrade() {
                p.seek(v);
            }
            glib::Propagation::Proceed
        });
        // the position is only asked for when somebody can see it
        let weak = Rc::downgrade(&p);
        p.card.connect_map(move |_| {
            let Some(p) = weak.upgrade() else { return };
            p.ask_position();
            let weak = Rc::downgrade(&p);
            p.stop_clock();
            p.clock.replace(Some(glib::timeout_add_seconds_local(1, move || match weak.upgrade() {
                Some(p) => {
                    if p.status() == "Playing" {
                        p.ask_position();
                    }
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            })));
        });
        let weak = Rc::downgrade(&p);
        p.card.connect_unmap(move |_| {
            if let Some(p) = weak.upgrade() {
                p.stop_clock();
            }
        });
        // to the app
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(&p);
        click.connect_released(move |g, _, _, _| {
            let Some(p) = weak.upgrade() else { return };
            let app = p.app.borrow().clone();
            if let Some(a) = app {
                crate::apps::show(a.upcast_ref());
                if let Some(popover) = g.widget().and_then(|w| w.ancestor(gtk::Popover::static_type())).and_downcast::<gtk::Popover>() {
                    popover.popdown();
                }
            }
        });
        texts.add_controller(click);

        let weak = Rc::downgrade(&p);
        let (Some(name), bus) = (p.proxy.name(), p.proxy.connection()) else { return p };
        bus.call(Some(&name), PATH, "org.freedesktop.DBus.Properties", "Get", Some(&(PREFIX, "DesktopEntry").to_variant()), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE, move |r| {
            let id = r.ok().and_then(|v| v.child_value(0).as_variant()).and_then(|v| v.get::<String>());
            if let Some(p) = weak.upgrade() {
                p.app.replace(id.and_then(|id| crate::notify::desktop_entry(&id)));
                p.show();
            }
        });
        p
    }

    fn property<T: glib::variant::FromVariant>(&self, name: &str) -> Option<T> {
        self.proxy.cached_property(name)?.get()
    }

    fn status(&self) -> String {
        self.property("PlaybackStatus").unwrap_or_default()
    }

    fn track(&self) -> Track {
        self.property::<HashMap<String, glib::Variant>>("Metadata").map(|m| Track::read(&m)).unwrap_or_default()
    }

    fn is_useful(&self) -> bool {
        let t = self.track();
        self.status() != "Stopped" && !(t.title.is_empty() && t.artist.is_empty()) || self.status() == "Playing"
    }

    fn show(self: &Rc<Self>) {
        let t = self.track();
        let app = self.app.borrow().as_ref().map(|a| a.display_name().to_string()).unwrap_or_default();
        self.title.set_text(if t.title.is_empty() { if app.is_empty() { "Unknown" } else { &app } } else { &t.title });
        let under = if t.artist.is_empty() && !t.title.is_empty() { &app } else { &t.artist };
        self.artist.set_text(under);
        self.artist.set_visible(!under.is_empty());
        let playing = self.status() == "Playing";
        self.play.set_icon_name(if playing { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" });
        self.play.set_tooltip_text(Some(if playing { "Pause" } else { "Play" }));
        let can = |k: &str| self.property::<bool>(k).unwrap_or(false);
        self.play.set_sensitive(can(if playing { "CanPause" } else { "CanPlay" }));
        self.previous.set_visible(can("CanGoPrevious"));
        self.next.set_visible(can("CanGoNext"));
        self.position.set_visible(t.length > 0);
        self.position.set_sensitive(can("CanSeek") && t.id.is_some());
        self.position.set_range(0.0, t.length.max(1) as f64);
        if self.card.is_mapped() {
            self.ask_position();
        }
        if *self.art.borrow() != t.art || self.cover.storage_type() == gtk::ImageType::Empty {
            self.art.replace(t.art.clone());
            self.plain_cover();
            self.load_cover(&t.art);
        }
    }

    fn plain_cover(&self) {
        match self.app.borrow().as_ref().and_then(|a| a.icon()) {
            Some(i) => self.cover.set_from_gicon(&i),
            None => self.cover.set_icon_name(Some("audio-x-generic-symbolic")),
        }
        self.tint.load_from_string("");
    }

    fn load_cover(self: &Rc<Self>, address: &str) {
        let weak = Rc::downgrade(self);
        let address = address.to_string();
        let show = move |data: Vec<u8>| {
            glib::spawn_future_local(async move {
                // reading the picture takes a moment
                let Ok(Some(c)) = gio::spawn_blocking(move || Cover::read(data)).await else { return };
                // the next track may have started
                if let Some(p) = weak.upgrade().filter(|p| *p.art.borrow() == address) {
                    let (r, g, b) = c.color;
                    p.cover.set_paintable(Some(&c.texture()));
                    p.tint.load_from_string(&format!(".media {{ background-image: linear-gradient(to right, rgb({r} {g} {b} / 0.85), rgb({r} {g} {b} / 0.25)); }}"));
                }
            });
        };
        let address = self.art.borrow().clone();
        if address.starts_with("file:") {
            let Some(path) = gio::File::for_uri(&address).path() else { return };
            if path.metadata().is_ok_and(|m| m.is_file() && m.len() as usize <= COVER_BYTES) {
                if let Ok(data) = std::fs::read(path) {
                    show(data);
                }
            }
        } else if address.starts_with("https://") {
            // music services; GIO has no http here
            let most = COVER_BYTES.to_string();
            let argv = ["curl", "-sfL", "--proto", "=https", "--max-time", "15", "--max-filesize", &most, "--", &address].map(OsStr::new);
            if let Ok(p) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE) {
                let done = p.clone();
                p.communicate_async(None, gio::Cancellable::NONE, move |r| {
                    if let (Ok((Some(data), _)), true) = (r, done.is_successful()) {
                        show(data.to_vec());
                    }
                });
            }
        }
    }

    fn stop_clock(&self) {
        if let Some(c) = self.clock.take() {
            c.remove();
        }
    }

    fn ask_position(self: &Rc<Self>) {
        let Some(name) = self.proxy.name() else { return };
        let weak = Rc::downgrade(self);
        // not in the signals: the cached one is old
        self.proxy.connection().call(Some(&name), PATH, "org.freedesktop.DBus.Properties", "Get", Some(&(PLAYER, "Position").to_variant()), None, gio::DBusCallFlags::NONE, 2000, gio::Cancellable::NONE, move |r| {
            let at = r.ok().and_then(|v| v.child_value(0).as_variant()).and_then(|v| v.get::<i64>());
            if let (Some(p), Some(at)) = (weak.upgrade(), at) {
                if p.seeking.borrow().is_none() {
                    p.position.set_value(at as f64);
                    p.show_times(at);
                }
            }
        });
    }

    fn show_times(&self, at: i64) {
        let length = self.track().length;
        self.times.set_text(&format!("{} / {}", minutes(at.clamp(0, length.max(0))), minutes(length)));
    }

    /// When the hand has stopped for a moment.
    fn seek(self: &Rc<Self>, to: f64) {
        let t = self.track();
        let (Some(id), to) = (t.id, (to as i64).clamp(0, t.length)) else { return };
        self.show_times(to);
        if let Some(s) = self.seeking.take() {
            s.remove();
        }
        let weak = Rc::downgrade(self);
        self.seeking.replace(Some(glib::timeout_add_local_once(Duration::from_millis(200), move || {
            if let Some(p) = weak.upgrade() {
                p.seeking.take();
                p.proxy.call("SetPosition", Some(&(id, to).to_variant()), gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, |_| {});
            }
        })));
    }
}

#[derive(Debug, Default, PartialEq)]
struct Track {
    id: Option<glib::variant::ObjectPath>,
    title: String,
    artist: String,
    art: String,
    /// microseconds
    length: i64,
}

impl Track {
    fn read(m: &HashMap<String, glib::Variant>) -> Track {
        let text = |k: &str| m.get(k).and_then(|v| v.get::<String>()).unwrap_or_default();
        Track {
            id: m.get("mpris:trackid").and_then(|v| v.str()).and_then(|s| glib::variant::ObjectPath::try_from(s.to_string()).ok()).filter(|p| !p.as_str().ends_with("/NoTrack")),
            title: text("xesam:title"),
            // a list; some send one
            artist: m.get("xesam:artist").and_then(|v| v.get::<Vec<String>>().map(|a| a.join(", ")).or_else(|| v.get())).unwrap_or_default(),
            art: text("mpris:artUrl"),
            // the type differs between players
            length: m.get("mpris:length").and_then(|v| v.get::<i64>().or_else(|| v.get::<u64>().map(|u| u as i64)).or_else(|| v.get::<f64>().map(|f| f as i64)).or_else(|| v.get::<i32>().map(i64::from))).unwrap_or(0).max(0),
        }
    }
}

fn minutes(us: i64) -> String {
    let s = us / 1_000_000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

struct Cover {
    size: (i32, i32, i32),
    alpha: bool,
    pixels: Vec<u8>,
    color: (u8, u8, u8),
}

impl Cover {
    fn read(data: Vec<u8>) -> Option<Cover> {
        // GTK reads JPEG itself; the gdk-pixbuf of SplashOS cannot
        let t = gdk::Texture::from_bytes(&glib::Bytes::from_owned(data)).ok()?;
        let mut d = gdk::TextureDownloader::new(&t);
        d.set_format(gdk::MemoryFormat::R8g8b8a8);
        let ((pixels, stride), w, h) = (d.download_bytes(), t.width(), t.height());
        // square, as the covers are; wide ones (video) keep their shape
        let side = |n: i32| (n * COVER * 3 / w.max(h)).max(1);
        let p = gdk_pixbuf::Pixbuf::from_bytes(&pixels, gdk_pixbuf::Colorspace::Rgb, true, 8, w, h, stride as i32);
        let p = p.scale_simple(side(w), side(h), gdk_pixbuf::InterpType::Bilinear)?;
        let pixels = p.read_pixel_bytes().to_vec();
        let color = color(&pixels, p.width() as usize, p.rowstride() as usize, if p.has_alpha() { 4 } else { 3 });
        Some(Cover { size: (p.width(), p.height(), p.rowstride()), alpha: p.has_alpha(), pixels, color })
    }

    fn texture(self) -> gdk::Texture {
        let f = if self.alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
        gdk::MemoryTexture::new(self.size.0, self.size.1, f, &glib::Bytes::from_owned(self.pixels), self.size.2 as usize).upcast()
    }
}

/// The colour of a picture: the mean, where strong colours count for more;
/// dark enough for white text.
fn color(pixels: &[u8], width: usize, stride: usize, channels: usize) -> (u8, u8, u8) {
    let (mut sum, mut all) = ([0f64; 3], 0f64);
    for row in pixels.chunks(stride.max(1)) {
        for p in row.get(..width * channels).unwrap_or(row).chunks_exact(channels) {
            let (most, least) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
            let weight = 4.0 + f64::from(most - least);
            (0..3).for_each(|i| sum[i] += f64::from(p[i]) * weight);
            all += weight;
        }
    }
    if all == 0.0 {
        return (0, 0, 0);
    }
    let c = sum.map(|s| s / all);
    let light = 0.3 * c[0] + 0.6 * c[1] + 0.1 * c[2];
    let dim = (90.0 / light.max(1.0)).min(1.0);
    let [r, g, b] = c.map(|x| (x * dim) as u8);
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks() {
        let m = |v: &[(&str, glib::Variant)]| Track::read(&v.iter().map(|(k, v)| (k.to_string(), v.clone())).collect());
        let t = m(&[
            ("mpris:trackid", glib::variant::ObjectPath::try_from("/a/1".to_string()).unwrap().to_variant()),
            ("xesam:title", "Song".to_variant()),
            ("xesam:artist", vec!["A", "B"].to_variant()),
            ("mpris:length", 61_000_000i64.to_variant()),
        ]);
        assert_eq!((t.id.unwrap().as_str(), t.title.as_str(), t.artist.as_str(), t.length), ("/a/1", "Song", "A, B", 61_000_000));
        // what players get wrong
        let t = m(&[("mpris:trackid", "spotify:track:1".to_variant()), ("xesam:artist", "One".to_variant()), ("mpris:length", 5u64.to_variant())]);
        assert_eq!((t.id.is_none(), t.artist.as_str(), t.length), (true, "One", 5));
        assert_eq!(m(&[("mpris:length", (-3i64).to_variant())]).length, 0);
        assert_eq!((minutes(61_000_000), minutes(3_725_000_000)), ("1:01".into(), "1:02:05".into()));
    }

    #[test]
    fn covers() {
        // a red JPEG of 320x180, as the still of a video
        let c = Cover::read(include_bytes!("../tests/cover.jpg").to_vec()).unwrap();
        assert_eq!((c.size.0, c.size.1), (168, 94));
        assert!(c.color.0 > 60 && c.color.1 < 20 && c.color.2 < 20, "{:?}", c.color);
        assert!(Cover::read(b"not a picture".to_vec()).is_none());
    }

    #[test]
    fn colors() {
        // white gets dark; one strong colour beats grey; padding is ignored
        let (r, g, b) = color(&[255; 12], 2, 6, 3);
        assert!(r == g && g == b && r <= 90);
        let (r, g, _) = color(&[200, 0, 0, 100, 100, 100, 0, 255], 2, 8, 3);
        assert!(r > g * 2, "{r} {g}");
        assert_eq!(color(&[], 0, 0, 4), (0, 0, 0));
    }
}
