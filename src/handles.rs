//! Points to grab at both ends of selected text, as on a phone, in every app:
//! what is selected, where that is on the window and a new selection all go
//! through the accessibility bus (AT-SPI), which GTK, Qt, Chromium, Firefox,
//! Electron and LibreOffice speak. Switched in Settings › Desktop.
//!
//! Only shown where the app lets its selection be changed. Apps have no signal
//! for scrolling, so while the points are shown their place is asked for: often
//! while it changes, so that they move with the text. Surf tells each step of
//! scrolling: Chromium says where things are only a few times a second.

mod logins;

use crate::desktopicons::settings_path;
use crate::system::debounced;
use crate::wayfire;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

const KEY: &str = "text-handles";
const TEXT: &str = "org.a11y.atspi.Text";
const EVENTS: &str = "org.a11y.atspi.Event.Object";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const DOCUMENT: &str = "org.a11y.atspi.Document";
const COMPONENT: &str = "org.a11y.atspi.Component";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Coordinates of the window.
const WINDOW: u32 = 1;
/// AT-SPI's role "password text".
const PASSWORD: u32 = 40;
const NUMBER: u32 = 52;
/// a field of GTK 4, but also a text of many lines
const TEXT_BOX: u32 = 61;
/// "Document web" and "entry".
const PAGE: u32 = 95;
const ENTRY: u32 = 79;
/// AT-SPI's roles for windows: alert, dialog, file chooser, frame, window.
const WINDOWS: [u32; 5] = [2, 16, 19, 23, 69];
/// The surface of one point, and what is drawn of it.
const SIZE: i32 = 32;
const DROP: i32 = 20;
/// The point that is held, while the other one follows the hand. Not 0: GTK does
/// not draw a window without anything in it, and the point would stay there.
const UNSEEN: f64 = 0.005;
/// How long a call to an app may take.
const PATIENCE: i32 = 1500;
/// Between two questions where the ends are, in milliseconds: while they move,
/// at rest, and after a while at rest.
const MOVING: u64 = 8;
const RESTING: u64 = 50;
const ASLEEP: u64 = 150;
/// How long they count as moving after the last change.
const MOVED: Duration = Duration::from_millis(250);
/// After Surf's last step, until Chromium says the right place again.
const SETTLED: Duration = Duration::from_millis(400);
const TIRED: Duration = Duration::from_secs(30);
/// How often everything is looked at again: is this still selected?
const AGAIN: Duration = Duration::from_millis(400);

/// How long to wait before asking again, when the last change was so long ago.
fn pace(still: Duration) -> u64 {
    match still {
        s if s < MOVED => MOVING,
        s if s < TIRED => RESTING,
        _ => ASLEEP,
    }
}

/// A rectangle on the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Place {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Text of an app: its name on the bus, and the object.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Text {
    app: String,
    path: String,
}

impl Text {
    fn read(v: &glib::Variant) -> Option<Text> {
        let t = Text { app: v.child_value(0).str()?.into(), path: v.child_value(1).str()?.into() };
        (!t.path.ends_with("/null")).then_some(t)
    }

    fn write(&self) -> Option<glib::Variant> {
        let path = glib::variant::ObjectPath::try_from(self.path.clone()).ok()?;
        Some((self.app.as_str(), path).to_variant())
    }
}

/// A place between two characters.
#[derive(Clone, Debug, PartialEq)]
struct Spot {
    text: Text,
    at: i32,
}

/// Where a text is in its app.
#[derive(Clone, Debug)]
struct Chain {
    window: Text,
    /// the web page it is on
    page: Option<Text>,
    holders: Vec<Text>,
}

/// The window in front.
#[derive(Clone, Debug, PartialEq)]
struct Front {
    id: u64,
    pid: i64,
    x: i32,
    y: i32,
    /// what the window measures, and what its surface does with its shadow
    size: (i32, i32),
    surface: Place,
    output: String,
}

impl Front {
    /// Some apps (GTK 3) count from the corner of the shadow: their own window
    /// is as large as the surface then, not as the window. What to add.
    fn shadow(&self, (w, h): (i32, i32)) -> (i32, i32) {
        let near = |a: (i32, i32)| (a.0 - w).abs() <= 1 && (a.1 - h).abs() <= 1;
        if near((self.surface.w, self.surface.h)) && !near(self.size) {
            (self.surface.x - self.x, self.surface.y - self.y)
        } else {
            (0, 0)
        }
    }
}

fn front() -> Option<Front> {
    let reply = wayfire::call("window-rules/get-focused-view", json!({}))?;
    read(&reply["info"])
}

/// A window as Wayfire tells it: since 0.11 its places are not whole numbers.
fn read(v: &serde_json::Value) -> Option<Front> {
    if v["role"] != "toplevel" || v["mapped"] != true || v["minimized"] == true {
        return None;
    }
    let n = |k: &str| v["geometry"][k].as_f64().map(|n| n.round() as i32);
    let b = |k: &str| v["base-geometry"][k].as_f64().unwrap_or(0.0).round() as i32;
    Some(Front { id: v["id"].as_u64()?, pid: v["pid"].as_i64().unwrap_or(0), x: n("x")?, y: n("y")?, size: (n("width")?, n("height")?), surface: Place { x: b("x"), y: b("y"), w: b("width"), h: b("height") }, output: v["output-name"].as_str().unwrap_or("").into() })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    First,
    Last,
}

/// The new selection when the point of `end` is at the place before character
/// `at`: there is always something selected, and the ends do not cross.
fn moved((start, end): (i32, i32), which: End, at: i32) -> (i32, i32) {
    match which {
        End::First => (at.clamp(0, end - 1), end),
        End::Last => (start, at.max(start + 1)),
    }
}

/// Where the surface of a point goes, next to a line of text at `x`; `y` is
/// under the line.
fn corner(which: End, x: i32, y: i32) -> (i32, i32) {
    match which {
        End::First => (x - SIZE + 1, y - 1),
        End::Last => (x - 1, y - 1),
    }
}

struct Point {
    window: gtk::Window,
    drop: gtk::Box,
}

impl Point {
    fn new(which: End) -> Point {
        let window = gtk::Window::builder().default_width(SIZE).default_height(SIZE).resizable(false).css_classes(["text-handle-window"]).build();
        window.init_layer_shell();
        window.set_namespace(Some("splash-text-handle"));
        window.set_layer(Layer::Overlay);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_exclusive_zone(-1);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Top, true);
        let drop = gtk::Box::builder()
            .width_request(DROP)
            .height_request(DROP)
            .halign(if which == End::First { gtk::Align::End } else { gtk::Align::Start })
            .valign(gtk::Align::Start)
            .css_classes(["text-handle", if which == End::First { "first" } else { "last" }])
            .build();
        window.set_child(Some(&drop));
        window.set_cursor_from_name(Some("grab"));
        Point { window, drop }
    }

    fn place(&self, monitor: &gdk::Monitor, (x, y): (i32, i32)) {
        self.window.set_monitor(Some(monitor));
        self.window.set_margin(Edge::Left, x);
        self.window.set_margin(Edge::Top, y);
        self.window.set_visible(true);
    }

    fn hide(&self) {
        self.window.set_visible(false);
    }
}

/// What is selected now.
#[derive(Clone)]
struct Shown {
    /// the text; or a web page, where a selection goes over several texts
    text: Text,
    page: bool,
    range: (Spot, Spot),
    front: Front,
    monitor: gdk::Monitor,
    /// where the ends are, with the line there
    ends: (Tip, Tip),
    /// the text field or page: points outside it are not shown
    bounds: Option<Place>,
}

/// A page that Surf scrolls.
struct Scroll {
    /// where the ends were before
    from: (Tip, Tip),
    by: (f64, f64),
}

/// Where the ends are after scrolling that far.
fn scrolled(ends: (Tip, Tip), (dx, dy): (f64, f64)) -> (Tip, Tip) {
    let (dx, dy) = (dx.round() as i32, dy.round() as i32);
    let tip = |(x, line): Tip| (x - dx, Place { x: line.x - dx, y: line.y - dy, ..line });
    (tip(ends.0), tip(ends.1))
}

type Tip = (i32, Place);

struct Drag {
    which: End,
    /// from the hand to the middle of the line at this end, on the window
    from: (f64, f64),
    /// where the hand is, when that was not looked at yet
    next: Option<(i32, i32)>,
    busy: bool,
    /// let go, but the last step is still on its way
    over: bool,
}

struct Handles {
    bus: gio::DBusConnection,
    first: Point,
    last: Point,
    /// what moves while an end is dragged: the surface that was grabbed has to
    /// stay where it is
    ghosts: (Point, Point),
    shown: RefCell<Option<Shown>>,
    drag: RefCell<Option<Drag>>,
    /// where the selection changed last, the newest first
    candidates: RefCell<Vec<Text>>,
    /// apps that do not let their selection be changed, and what is not known
    refuses: RefCell<HashMap<Text, bool>>,
    chains: RefCell<HashMap<Text, Chain>>,
    /// a look that started later makes this one pointless
    look: Cell<u64>,
    /// the selection changed after the last look
    changing: Cell<bool>,
    /// looks since then that found nothing: a busy app can be too late
    misses: Cell<u8>,
    /// something is selected, but scrolled to where it has no place
    away: Cell<bool>,
    /// when the ends moved last, and when everything was looked at
    moved: Cell<Instant>,
    looked: Cell<Instant>,
    scroll: RefCell<Option<Scroll>>,
    /// this text stays where it is when the page scrolls
    fixed: Cell<bool>,
    subscription: RefCell<Option<gio::SignalSubscriptionId>>,
    /// Surf's steps, on the session bus
    steps: RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>,
    pending: RefCell<Option<glib::SourceId>>,
}

thread_local! {
    static NOW: RefCell<Option<Rc<Handles>>> = const { RefCell::new(None) };
    static WANTED: Cell<bool> = const { Cell::new(false) };
}

fn wanted() -> bool {
    let all: Value = std::fs::read_to_string(settings_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    all[KEY].as_bool().unwrap_or(true)
}

/// Apps only describe their texts while something asks for that. Not switched
/// off again when a screen reader is there.
async fn announce(on: bool) {
    let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else { return };
    let ask = |method: &'static str, args: glib::Variant| {
        bus.call_future(Some("org.a11y.Bus"), "/org/a11y/bus", "org.freedesktop.DBus.Properties", method, Some(&args), None, gio::DBusCallFlags::NONE, 5000)
    };
    if !on {
        let reader = ask("Get", ("org.a11y.Status", "ScreenReaderEnabled").to_variant()).await.ok().and_then(|v| v.child_value(0).as_variant()?.get::<bool>());
        if reader != Some(false) {
            return;
        }
    }
    if let Err(e) = ask("Set", ("org.a11y.Status", "IsEnabled", on.to_variant()).to_variant()).await {
        eprintln!("splash-shell: no accessibility bus for the text handles: {e}");
    }
}

async fn connect() -> Result<gio::DBusConnection, glib::Error> {
    let session = gio::bus_get_future(gio::BusType::Session).await?;
    let address = session.call_future(Some("org.a11y.Bus"), "/org/a11y/bus", "org.a11y.Bus", "GetAddress", None, None, gio::DBusCallFlags::NONE, 10_000).await?;
    let address: String = address.child_value(0).get().unwrap_or_default();
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    let bus = gio::DBusConnection::for_address_future(&address, flags, None).await?;
    bus.set_exit_on_close(false);
    bus.call_future(Some("org.a11y.atspi.Registry"), "/org/a11y/atspi/registry", "org.a11y.atspi.Registry", "RegisterEvent", Some(&("object:text-selection-changed",).to_variant()), None, gio::DBusCallFlags::NONE, 10_000).await?;
    Ok(bus)
}

fn switch() {
    let on = wanted();
    if WANTED.replace(on) == on {
        return;
    }
    glib::spawn_future_local(async move {
        announce(on).await;
        if !on {
            NOW.take();
            return;
        }
        match connect().await {
            Ok(bus) if WANTED.get() => {
                NOW.replace(Some(Handles::new(bus)));
            }
            Ok(_) => {}
            Err(e) => {
                WANTED.set(false);
                eprintln!("splash-shell: no text handles: {e}");
            }
        }
    });
}

/// On and off now, and when it is switched.
pub fn follow() {
    switch();
    logins::follow();
    let file = gio::File::for_path(settings_path());
    if let Ok(m) = file.monitor(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
        let changed = debounced(200, switch);
        m.connect_changed(move |_, _, _, _| changed());
        // followed for as long as the shell runs
        std::mem::forget(m);
    }
}

/// Another window is in front, or one was moved.
pub fn windows_changed() {
    let now = NOW.with(|n| n.borrow().clone());
    if let Some(h) = now.filter(|h| h.drag.borrow().is_none() && (h.shown.borrow().is_some() || !h.candidates.borrow().is_empty())) {
        h.misses.set(0);
        h.hide();
        h.soon(150);
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        if let Some(s) = self.subscription.take() {
            #[allow(deprecated)]
            self.bus.signal_unsubscribe(s);
        }
        if let Some((bus, s)) = self.steps.take() {
            #[allow(deprecated)]
            bus.signal_unsubscribe(s);
        }
        if let Some(p) = self.pending.take() {
            p.remove();
        }
        for p in [&self.first, &self.last, &self.ghosts.0, &self.ghosts.1] {
            p.window.destroy();
        }
        self.bus.close(gio::Cancellable::NONE, |_| {});
    }
}

impl Handles {
    fn new(bus: gio::DBusConnection) -> Rc<Handles> {
        let h = Rc::new(Handles {
            bus: bus.clone(),
            first: Point::new(End::First),
            last: Point::new(End::Last),
            ghosts: (Point::new(End::First), Point::new(End::Last)),
            shown: RefCell::default(),
            drag: RefCell::default(),
            candidates: RefCell::default(),
            refuses: RefCell::default(),
            chains: RefCell::default(),
            look: Cell::new(0),
            changing: Cell::new(false),
            misses: Cell::new(0),
            away: Cell::new(false),
            moved: Cell::new(Instant::now()),
            looked: Cell::new(Instant::now()),
            scroll: RefCell::default(),
            fixed: Cell::new(false),
            subscription: RefCell::default(),
            steps: RefCell::default(),
            pending: RefCell::default(),
        });
        let me = Rc::downgrade(&h);
        #[allow(deprecated)]
        let s = bus.signal_subscribe(None, Some(EVENTS), Some("TextSelectionChanged"), None, None, gio::DBusSignalFlags::NONE, move |_, sender, path, _, _, _| {
            if let Some(h) = me.upgrade() {
                h.selected(Text { app: sender.into(), path: path.into() });
            }
        });
        h.subscription.replace(Some(s));
        if let Ok(session) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
            let me = Rc::downgrade(&h);
            #[allow(deprecated)]
            let s = session.signal_subscribe(None, Some("com.splashos.Surf.Page"), Some("Scrolled"), Some("/com/splashos/Surf/Page"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, step| {
                if let (Some(h), Some((pid, x, y))) = (me.upgrade(), step.get::<(u32, f64, f64)>()) {
                    h.page_scrolled(pid, (x, y));
                }
            });
            h.steps.replace(Some((session, s)));
        }
        for (point, which) in [(&h.first, End::First), (&h.last, End::Last)] {
            let drag = gtk::GestureDrag::new();
            let me = Rc::downgrade(&h);
            drag.connect_drag_begin(move |_, _, _| if let Some(h) = me.upgrade() {
                h.begin(which);
            });
            let me = Rc::downgrade(&h);
            drag.connect_drag_update(move |_, x, y| if let Some(h) = me.upgrade() {
                h.drag_to(x, y);
            });
            let me = Rc::downgrade(&h);
            drag.connect_drag_end(move |_, _, _| if let Some(h) = me.upgrade() {
                h.end();
            });
            point.window.add_controller(drag);
        }
        for g in [&h.ghosts.0, &h.ghosts.1] {
            g.window.connect_realize(|w| if let Some(s) = w.surface() {
                s.set_input_region(&gtk::cairo::Region::create());
            });
        }
        h
    }

    async fn ask(&self, t: &Text, interface: &str, method: &str, args: Option<glib::Variant>) -> Option<glib::Variant> {
        self.bus.call_future(Some(&t.app), &t.path, interface, method, args.as_ref(), None, gio::DBusCallFlags::NONE, PATIENCE).await.ok()
    }

    async fn place(&self, t: &Text, at: i32) -> Option<Place> {
        let v = self.ask(t, TEXT, "GetCharacterExtents", Some((at, WINDOW).to_variant())).await?;
        let (x, y, w, h) = v.get::<(i32, i32, i32, i32)>()?;
        // what is not on the screen has no size, or is at -1,-1
        (h > 0 && w >= 0 && (x, y) != (-1, -1)).then_some(Place { x, y, w, h })
    }

    fn selected(self: &Rc<Self>, t: Text) {
        if self.drag.borrow().is_some() {
            return;
        }
        // (one text can lose its selection because of another)
        let mut all = self.candidates.borrow_mut();
        self.misses.set(0);
        self.fixed.set(false);
        if !self.changing.replace(true) {
            all.clear();
        }
        all.retain(|c| *c != t);
        all.insert(0, t);
        all.truncate(6);
        drop(all);
        self.hide();
        // (while it is being selected this comes with every move)
        self.soon(250);
    }

    fn hide(&self) {
        self.look.set(self.look.get() + 1);
        self.shown.take();
        self.scroll.take();
        for p in [&self.first, &self.last, &self.ghosts.0, &self.ghosts.1] {
            p.hide();
            p.drop.set_opacity(1.0);
        }
    }

    fn soon(self: &Rc<Self>, ms: u64) {
        self.later(ms, true);
    }

    /// Looks at everything, or only at where the ends are.
    fn later(self: &Rc<Self>, ms: u64, everything: bool) {
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || if let Some(h) = me.upgrade() {
            h.pending.take();
            glib::spawn_future_local(async move { if everything { h.look().await } else { h.keep_up().await } });
        });
        if let Some(old) = self.pending.replace(Some(id)) {
            old.remove();
        }
    }

    /// Is this app the one in front? In a Flatpak a helper speaks for it.
    async fn is_front(&self, t: &Text, f: &Front) -> bool {
        let Some(pid) = self.bus.call_future(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetConnectionUnixProcessID", Some(&(&t.app,).to_variant()), None, gio::DBusCallFlags::NONE, PATIENCE).await.ok().and_then(|v| v.child_value(0).get::<u32>()) else {
            return false;
        };
        if i64::from(pid) == f.pid {
            return true;
        }
        let name = |p: i64| std::fs::read_to_string(format!("/proc/{p}/comm")).unwrap_or_default();
        name(pid.into()).starts_with("xdg-dbus-proxy") || related(pid.into(), f.pid)
    }

    /// What is selected, and where it is.
    async fn find(&self) -> Option<Shown> {
        let f = front()?;
        let all = self.candidates.borrow().clone();
        for t in all {
            if self.is_front(&t, &f).await {
                if let Some(s) = self.find_in(t, f.clone()).await {
                    return Some(s);
                }
            }
        }
        None
    }

    async fn find_in(&self, t: Text, f: Front) -> Option<Shown> {
        let role = self.role(&t).await?;
        if role == PASSWORD {
            return None;
        }
        let page = if role == ENTRY { None } else { self.chain(&t).await.and_then(|c| c.page) };
        let mut found = None;
        if let Some(page) = page {
            found = self.selection(&page, true).await.map(|range| (page, true, range));
        }
        let (text, page, range) = match found {
            Some(f) => f,
            None => {
                let range = self.selection(&t, false).await?;
                (t, false, range)
            }
        };
        let known = self.refuses.borrow().get(&text).copied();
        let refuses = match known {
            Some(r) => r,
            // the same again: only to hear whether it can be done
            None => {
                let r = !self.select(&text, page, &range).await;
                let mut all = self.refuses.borrow_mut();
                if all.len() > 500 {
                    all.clear();
                }
                all.insert(text.clone(), r);
                r
            }
        };
        if refuses {
            return None;
        }
        let f = self.origin(&text, f).await?;
        let bounds = self.bounds(&text).await;
        let Some(ends) = self.tips(&range).await else {
            self.away.set(true);
            return None;
        };
        let monitors: Vec<gdk::Monitor> = gdk::Display::default()?.monitors().iter::<gdk::Monitor>().filter_map(Result::ok).collect();
        let monitor = monitors.iter().find(|m| m.connector().as_deref() == Some(f.output.as_str())).or(monitors.first())?.clone();
        Some(Shown { text, page, range, front: f, monitor, ends, bounds })
    }

    /// The one selection there is.
    async fn selection(&self, t: &Text, page: bool) -> Option<(Spot, Spot)> {
        if page {
            let all = self.ask(t, DOCUMENT, "GetTextSelections", None).await?.child_value(0);
            if all.n_children() != 1 {
                return None;
            }
            let one = all.child_value(0);
            let spot = |i: usize| Some(Spot { text: Text::read(&one.child_value(i))?, at: one.child_value(i + 1).get::<i32>()? });
            let (first, last) = (spot(0)?, spot(2)?);
            return (first != last && first.at >= 0 && last.at >= 0).then_some((first, last));
        }
        if self.ask(t, TEXT, "GetNSelections", None).await?.child_value(0).get::<i32>()? != 1 {
            return None;
        }
        let (a, b) = self.ask(t, TEXT, "GetSelection", Some((0i32,).to_variant())).await?.get::<(i32, i32)>()?;
        let spot = |at: i32| Spot { text: t.clone(), at };
        (a.min(b) >= 0 && a != b).then(|| (spot(a.min(b)), spot(a.max(b))))
    }

    async fn select(&self, t: &Text, page: bool, (first, last): &(Spot, Spot)) -> bool {
        let done = if page {
            let (Some(a), Some(b)) = (first.text.write(), last.text.write()) else { return false };
            let one = glib::Variant::tuple_from_iter([a, first.at.to_variant(), b, last.at.to_variant(), false.to_variant()]);
            let all = glib::Variant::array_from_iter_with_type(one.type_(), [&one]);
            self.ask(t, DOCUMENT, "SetTextSelections", Some(glib::Variant::tuple_from_iter([all]))).await
        } else {
            self.ask(t, TEXT, "SetSelection", Some((0i32, first.at, last.at).to_variant())).await
        };
        done.and_then(|v| v.child_value(0).get::<bool>()) == Some(true)
    }

    async fn role(&self, t: &Text) -> Option<u32> {
        self.ask(t, ACCESSIBLE, "GetRole", None).await?.child_value(0).get()
    }

    async fn count(&self, t: &Text) -> Option<i32> {
        self.ask(t, PROPERTIES, "Get", Some((TEXT, "CharacterCount").to_variant())).await?.child_value(0).as_variant()?.get()
    }

    async fn tips(&self, range: &(Spot, Spot)) -> Option<(Tip, Tip)> {
        Some((self.tip(&range.0, End::First).await?, self.tip(&range.1, End::Last).await?))
    }

    /// The side of the text at an end of the selection, and its line.
    async fn tip(&self, spot: &Spot, which: End) -> Option<Tip> {
        let (t, at) = (&spot.text, spot.at);
        let before = async |t: &Text, at: i32| self.place(t, at - 1).await.map(|p| (p.x + p.w, p));
        if which == End::First {
            if let Some(p) = self.place(t, at).await {
                return Some((p.x, p));
            }
            return if at > 0 { before(t, at).await } else { None };
        }
        if at > 0 {
            return before(t, at).await;
        }
        // a whole paragraph is selected up to the start of the next one
        if let Some(t) = self.previous(t).await {
            if let Some(tip) = before(&t, self.count(&t).await.unwrap_or(0)).await {
                return Some(tip);
            }
        }
        self.place(t, 0).await.map(|p| (p.x, p))
    }

    /// The text just before this one.
    async fn previous(&self, t: &Text) -> Option<Text> {
        let index = self.ask(t, ACCESSIBLE, "GetIndexInParent", None).await?.child_value(0).get::<i32>()?;
        let up = Text::read(&self.ask(t, PROPERTIES, "Get", Some((ACCESSIBLE, "Parent").to_variant())).await?.child_value(0).as_variant()?)?;
        if index < 1 {
            return None;
        }
        let t = Text::read(&self.ask(&up, ACCESSIBLE, "GetChildAtIndex", Some((index - 1,).to_variant())).await?.child_value(0))?;
        (self.count(&t).await? > 0).then_some(t)
    }

    /// What the places of this text are counted from: the window, and what other
    /// processes' texts are embedded in (the page of a browser in GTK).
    async fn chain(&self, t: &Text) -> Option<Chain> {
        if let Some(c) = self.chains.borrow().get(t) {
            return Some(c.clone());
        }
        let mut at = t.clone();
        let mut holders = Vec::new();
        let mut page = None;
        for _ in 0..80 {
            let role = self.role(&at).await?;
            if WINDOWS.contains(&role) {
                let chain = Chain { window: at, page, holders };
                let mut all = self.chains.borrow_mut();
                if all.len() > 500 {
                    all.clear();
                }
                all.insert(t.clone(), chain.clone());
                return Some(chain);
            }
            if role == PAGE {
                // (the outermost: frames are pages in a page)
                page = Some(at.clone());
            }
            let up = Text::read(&self.ask(&at, PROPERTIES, "Get", Some((ACCESSIBLE, "Parent").to_variant())).await?.child_value(0).as_variant()?)?;
            if up == at {
                return None;
            }
            // (an embedded page itself is not asked where it is: Chromium would
            // ask its own process, and wait for that)
            if up.app != at.app {
                holders.push(up.clone());
            }
            at = up;
        }
        None
    }

    async fn extents(&self, t: &Text) -> Option<Place> {
        let (x, y, w, h) = self.ask(t, COMPONENT, "GetExtents", Some((WINDOW,).to_variant())).await?.child_value(0).get::<(i32, i32, i32, i32)>()?;
        Some(Place { x, y, w, h })
    }

    /// The window, from where this text counts.
    async fn origin(&self, t: &Text, mut f: Front) -> Option<Front> {
        // (without a window: apps that count from the window anyway)
        let Some(chain) = self.chain(t).await else { return Some(f) };
        let window = self.extents(&chain.window).await?;
        let (x, y) = f.shadow((window.w, window.h));
        (f.x, f.y) = (f.x + x, f.y + y);
        for holder in &chain.holders {
            let p = self.extents(holder).await?;
            (f.x, f.y) = (f.x + p.x, f.y + p.y);
        }
        Some(f)
    }

    async fn look(self: &Rc<Self>) {
        let turn = self.look.get() + 1;
        self.look.set(turn);
        self.changing.set(false);
        self.looked.set(Instant::now());
        self.away.set(false);
        let found = self.find().await;
        if self.look.get() != turn || self.drag.borrow().is_some() {
            return;
        }
        let Some(s) = found else {
            self.hide();
            // it can be scrolled back
            if self.away.get() {
                return self.soon(300);
            }
            // another selection can change that, or another window
            if self.misses.replace(self.misses.get() + 1) < 2 {
                self.soon(700);
            }
            return;
        };
        // the window moves: back when that is over
        let moving = self.shown.borrow().as_ref().is_some_and(|old| old.front != s.front);
        if moving {
            self.first.hide();
            self.last.hide();
            self.shown.replace(Some(s));
            return self.soon(150);
        }
        if self.shown.borrow().as_ref().is_none_or(|old| old.ends != s.ends) {
            self.moved.set(Instant::now());
        }
        self.scroll.take();
        self.show(&s);
        self.misses.set(0);
        self.shown.replace(Some(s));
        self.later(pace(self.moved.get().elapsed()), false);
    }

    /// Moves the points along with their text, when that scrolls.
    async fn keep_up(self: &Rc<Self>) {
        let turn = self.look.get();
        let Some(mut s) = self.shown.borrow().clone() else { return };
        let still = self.moved.get().elapsed();
        if self.scroll.borrow().is_none() && still >= MOVED && self.looked.get().elapsed() >= AGAIN {
            return self.look().await;
        }
        let ends = self.tips(&s.range).await;
        let bounds = if ends.is_some_and(|e| e != s.ends) { self.bounds(&s.text).await } else { s.bounds };
        if self.look.get() != turn || self.drag.borrow().is_some() {
            return;
        }
        // the page was scrolled, but this did not go along
        if let Some(scroll) = self.scroll.take() {
            self.fixed.set(ends == Some(scroll.from) && s.ends != scroll.from);
        }
        let Some(ends) = ends else { return self.look().await };
        if ends != s.ends {
            self.moved.set(Instant::now());
            (s.ends, s.bounds) = (ends, bounds);
            self.show(&s);
            self.shown.replace(Some(s));
        }
        self.later(pace(self.moved.get().elapsed()), false);
    }

    /// Surf scrolled its page: the points go along at once, and are looked at
    /// again when it stops.
    fn page_scrolled(self: &Rc<Self>, pid: u32, (dx, dy): (f64, f64)) {
        if self.drag.borrow().is_some() || self.fixed.get() {
            return;
        }
        let mut shown = self.shown.borrow_mut();
        let Some(s) = shown.as_mut().filter(|s| s.page && s.front.pid == i64::from(pid)) else { return };
        // (what is being asked now is about the place before)
        self.look.set(self.look.get() + 1);
        let now = Instant::now();
        let mut scroll = self.scroll.borrow_mut();
        let scroll = scroll.get_or_insert(Scroll { from: s.ends, by: (0.0, 0.0) });
        scroll.by = (scroll.by.0 + dx, scroll.by.1 + dy);
        s.ends = scrolled(scroll.from, scroll.by);
        self.show(s);
        self.moved.set(now);
        self.later(SETTLED.as_millis() as u64, false);
    }

    async fn bounds(&self, t: &Text) -> Option<Place> {
        self.extents(t).await.filter(|b| b.w > 0 && b.h > 0)
    }

    /// Puts the points at the ends; not at one that is scrolled out of its text
    /// field or page.
    fn show(&self, s: &Shown) {
        let inside = |x: i32, y: i32| s.bounds.is_none_or(|b| x >= b.x - 2 && x <= b.x + b.w + 2 && y >= b.y - 2 && y <= b.y + b.h + 2);
        for (p, which) in [(&self.first, End::First), (&self.last, End::Last)] {
            let (x, line) = *end(&s.ends, which);
            if inside(x, line.y + line.h / 2) {
                p.place(&s.monitor, corner(which, s.front.x + x, s.front.y + line.y + line.h));
            } else {
                p.hide();
            }
        }
    }

    fn begin(&self, which: End) {
        let Some(s) = self.shown.borrow().clone() else { return };
        self.look.set(self.look.get() + 1);
        if let Some(p) = self.pending.take() {
            p.remove();
        }
        let (x, line) = *end(&s.ends, which);
        self.drag.replace(Some(Drag { which, from: (x.into(), f64::from(line.y) + f64::from(line.h) / 2.0), next: None, busy: false, over: false }));
        let (point, ghost) = if which == End::First { (&self.first, &self.ghosts.0) } else { (&self.last, &self.ghosts.1) };
        ghost.place(&s.monitor, corner(which, s.front.x + x, s.front.y + line.y + line.h));
        point.drop.set_opacity(UNSEEN);
    }

    fn drag_to(self: &Rc<Self>, dx: f64, dy: f64) {
        let mut drag = self.drag.borrow_mut();
        let Some(d) = drag.as_mut() else { return };
        d.next = Some(((d.from.0 + dx).round() as i32, (d.from.1 + dy).round() as i32));
        if !d.busy {
            d.busy = true;
            let me = self.clone();
            glib::spawn_future_local(async move { me.work().await });
        }
    }

    /// One question at a time: the app may be slower than the hand.
    async fn work(self: Rc<Self>) {
        // the last answer on a page, and how often it was asked for again
        let mut said: (Option<Spot>, u8) = (None, 0);
        loop {
            let (which, at) = {
                let mut drag = self.drag.borrow_mut();
                let Some(d) = drag.as_mut() else { return };
                let Some(at) = d.next.take() else {
                    d.busy = false;
                    let over = d.over;
                    drop(drag);
                    if over {
                        self.finish();
                    }
                    return;
                };
                (d.which, at)
            };
            let Some(s) = self.shown.borrow().clone() else { return self.finish() };
            let range = if s.page {
                let spot = self.on_page(&s, which, at).await;
                // Chromium looks at the page after it answered: what it says
                // first can be about the place before
                let resting = |d: &Drag| d.next.is_none();
                let rests = self.drag.borrow().as_ref().is_some_and(resting);
                if !rests {
                    said = (spot.clone(), 0);
                } else if said.1 < 4 && (said.1 == 0 || spot.is_none() || said.0 != spot) {
                    said = (spot.clone(), said.1 + 1);
                    glib::timeout_future(Duration::from_millis(50)).await;
                    if let Some(d) = self.drag.borrow_mut().as_mut().filter(|d| resting(d)) {
                        d.next = Some(at);
                    }
                } else {
                    said = (None, 0);
                }
                let Some(spot) = spot else { continue };
                let (range, other) = match which {
                    End::First => ((spot, s.range.1.clone()), s.ends.1),
                    End::Last => ((s.range.0.clone(), spot), s.ends.0),
                };
                // the same place can have two names there
                let Some((x, line)) = self.tip(end(&range, which), which).await else { continue };
                if (x, line.y) == (other.0, other.1.y) || range == s.range || !self.select(&s.text, true, &range).await {
                    continue;
                }
                range
            } else {
                let Some(offset) = self.boundary(&s.text, at).await else { continue };
                let (a, b) = moved((s.range.0.at, s.range.1.at), which, offset);
                let spot = |at: i32| Spot { text: s.text.clone(), at };
                let range = (spot(a), spot(b));
                if range == s.range || !self.select(&s.text, false, &range).await {
                    continue;
                }
                range
            };
            let new = self.tip(end(&range, which), which).await;
            let mut shown = self.shown.borrow_mut();
            let Some(now) = shown.as_mut() else { return };
            now.range = range;
            if let Some((x, line)) = new {
                if which == End::First {
                    now.ends.0 = (x, line);
                } else {
                    now.ends.1 = (x, line);
                }
                let ghost = if which == End::First { &self.ghosts.0 } else { &self.ghosts.1 };
                if self.drag.borrow().is_some() {
                    ghost.place(&now.monitor, corner(which, now.front.x + x, now.front.y + line.y + line.h));
                }
            }
        }
    }

    /// The nearest place in the text of a page.
    async fn on_page(&self, s: &Shown, which: End, (x, y): (i32, i32)) -> Option<Spot> {
        let at = async |x: i32| Text::read(&self.ask(&s.text, COMPONENT, "GetAccessibleAtPoint", Some((x, y, WINDOW).to_variant())).await?.child_value(0)).filter(|t| *t != s.text);
        if let Some(text) = at(x).await {
            // (what is in a field is not selected together with the page)
            if self.role(&text).await == Some(ENTRY) {
                return None;
            }
            if let Some(at) = self.boundary(&text, (x, y)).await {
                return Some(Spot { text, at });
            }
        }
        // next to the text: the same line, in the column of what is selected
        let column = self.extents(&end(&s.range, which).text).await?;
        let text = at(x.clamp(column.x + 1, (column.x + column.w - 2).max(column.x + 1))).await?;
        let at = self.search(&text, (x, y)).await?;
        Some(Spot { text, at })
    }

    /// The place between two characters that is nearest.
    async fn boundary(&self, t: &Text, (x, y): (i32, i32)) -> Option<i32> {
        let offset = self.ask(t, TEXT, "GetOffsetAtPoint", Some((x, y, WINDOW).to_variant())).await?.child_value(0).get::<i32>()?;
        if offset < 0 {
            return self.search(t, (x, y)).await;
        }
        let half = self.place(t, offset).await.is_some_and(|p| p.y <= y && y < p.y + p.h && x > p.x + p.w / 2 && x <= p.x + p.w + 1);
        Some(offset + i32::from(half))
    }

    /// The same for an app that does not know what is at a point (entries of
    /// GTK 3): by where its characters are.
    async fn search(&self, t: &Text, (x, y): (i32, i32)) -> Option<i32> {
        let count = self.count(t).await?;
        // one line: above and below it count as well
        let (top, bottom) = (self.place(t, 0).await?, self.place(t, count - 1).await?);
        let y = y.clamp(top.y, (bottom.y + bottom.h - 1).max(top.y));
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            let p = self.place(t, middle).await?;
            if p.y + p.h <= y || (p.y <= y && p.x + p.w / 2 < x) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Some(low)
    }

    /// Let go.
    fn end(self: &Rc<Self>) {
        let mut drag = self.drag.borrow_mut();
        let Some(d) = drag.as_mut() else { return };
        d.over = true;
        let busy = d.busy;
        drop(drag);
        if !busy {
            self.finish();
        }
    }

    fn finish(self: &Rc<Self>) {
        self.drag.take();
        self.soon(120);
        let me = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(260), move || if let Some(h) = me.upgrade().filter(|h| h.drag.borrow().is_none()) {
            for (p, g) in [(&h.first, &h.ghosts.0), (&h.last, &h.ghosts.1)] {
                g.hide();
                p.drop.set_opacity(1.0);
            }
        });
    }
}

fn end<T>(both: &(T, T), which: End) -> &T {
    match which {
        End::First => &both.0,
        End::Last => &both.1,
    }
}

/// Is one of them started by the other? (Browsers and Electron have more than
/// one process.)
fn related(a: i64, b: i64) -> bool {
    let parent = |p: i64| -> Option<i64> { std::fs::read_to_string(format!("/proc/{p}/stat")).ok()?.rsplit(')').next()?.split_whitespace().nth(1)?.parse().ok() };
    let up = |from: i64, to: i64| std::iter::successors(Some(from), |p| parent(*p).filter(|p| *p > 1)).take(6).any(|p| p == to);
    a > 1 && b > 1 && (up(a, b) || up(b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_do_not_cross() {
        assert_eq!(moved((3, 8), End::First, 5), (5, 8));
        assert_eq!(moved((3, 8), End::First, 12), (7, 8));
        assert_eq!(moved((3, 8), End::First, -1), (0, 8));
        assert_eq!(moved((3, 8), End::Last, 20), (3, 20));
        assert_eq!(moved((3, 8), End::Last, 1), (3, 4));
    }

    #[test]
    fn asks_often_while_it_moves() {
        let at = |ms: u64| pace(Duration::from_millis(ms));
        assert_eq!([at(0), at(200), at(300), at(29_000), at(31_000)], [MOVING, MOVING, RESTING, RESTING, ASLEEP]);
    }

    #[test]
    fn scrolls_along() {
        let tip = |x, y| (x, Place { x, y, w: 9, h: 20 });
        // steps of less than a pixel add up
        let by = (0..10).fold((0.0, 0.0), |by, _| (by.0 + 0.1, by.1 + 4.25));
        assert_eq!(scrolled((tip(50, 300), tip(90, 320)), by), (tip(49, 257), tip(89, 277)));
    }

    #[test]
    fn windows_of_wayfire() {
        let place = |x: serde_json::Value| json!({"x": x, "y": 40, "width": 628.0, "height": 852});
        for x in [json!(1288), json!(1288.0), json!(1287.6)] {
            let v = json!({"id": 5, "pid": 7, "role": "toplevel", "mapped": true, "minimized": false, "output-name": "A", "geometry": place(x.clone()), "base-geometry": place(x)});
            let f = read(&v).unwrap();
            assert_eq!((f.x, f.y, f.size), (1288, 40, (628, 852)));
            assert_eq!((f.surface.x, f.surface.w), (1288, 628));
        }
        assert!(read(&json!({"role": "toplevel", "mapped": true, "minimized": true})).is_none());
    }

    #[test]
    fn shadows() {
        let f = Front { id: 1, pid: 1, x: 370, y: 291, size: (540, 350), surface: Place { x: 344, y: 268, w: 592, h: 402 }, output: String::new() };
        assert_eq!(f.shadow((592, 402)), (-26, -23));
        assert_eq!(f.shadow((540, 350)), (0, 0));
        assert_eq!(f.shadow((100, 100)), (0, 0));
        // maximized: no shadow
        let full = Front { surface: Place { x: 370, y: 291, w: 540, h: 350 }, ..f };
        assert_eq!(full.shadow((540, 350)), (0, 0));
    }

    #[test]
    fn families() {
        let me = i64::from(std::process::id());
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        assert!(related(child.id().into(), me) && related(me, child.id().into()));
        assert!(!related(me, 1) && !related(child.id().into(), 0));
        let _ = child.kill();
        let _ = child.wait();
    }
}
