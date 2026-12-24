//! Screenshots and screen recordings, as in GNOME. Print holds the screen
//! still and asks what to take: an area, a monitor or a window (S, C, W);
//! V switches between picture and film, P shows the pointer, A records what
//! the computer plays and M the microphone; D draws on the picture first
//! (src/markup.rs). Enter or Space takes it, Escape does not. Shift+Print takes everything at once,
//! Alt+Print the window in use. Pictures go to Pictures/Screenshots and the
//! clipboard, films to Videos/Screencasts (src/recorder.rs).

use crate::capture::{self, Camera, Frame, Region};
use crate::markup::{self, Mark, Pixels, Tool};
use crate::recorder::{Film, Recorder, What};
use crate::soundtrack::Sound;
use crate::wayfire;
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk, pango};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

// ---- the area ----------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// What of an area is held: its sides, all of it, or nothing (a new one).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hold {
    Sides { left: bool, right: bool, top: bool, bottom: bool },
    Whole,
    New,
}

/// This close to a side is on it.
const NEAR: f64 = 12.0;
/// Smaller was a click, not an area.
const LEAST: f64 = 8.0;

impl Area {
    fn rect(self) -> graphene::Rect {
        graphene::Rect::new(self.x as f32, self.y as f32, self.w as f32, self.h as f32)
    }

    fn has(self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    fn hold(self, x: f64, y: f64) -> Hold {
        let (r, b) = (self.x + self.w, self.y + self.h);
        if x < self.x - NEAR || x > r + NEAR || y < self.y - NEAR || y > b + NEAR {
            return Hold::New;
        }
        let near = |a: f64, b: f64| (a - b).abs() <= NEAR;
        // a small one can still be moved: only half of it is sides
        let inner = |len: f64| len / 4.0;
        let (left, right) = (near(x, self.x) && x - self.x <= inner(self.w), near(x, r) && r - x <= inner(self.w));
        let (top, bottom) = (near(y, self.y) && y - self.y <= inner(self.h), near(y, b) && b - y <= inner(self.h));
        if left || right || top || bottom {
            Hold::Sides { left, right, top, bottom }
        } else {
            Hold::Whole
        }
    }

    /// After dragging what is held from `from` to `to`, on a screen of `w` x `h`.
    fn dragged(self, hold: Hold, from: (f64, f64), to: (f64, f64), (w, h): (f64, f64)) -> Area {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let between = |a: f64, b: f64, most: f64| {
            let (a, b) = (a.clamp(0.0, most), b.clamp(0.0, most));
            (a.min(b), (a - b).abs())
        };
        match hold {
            Hold::Whole => Area { x: (self.x + dx).clamp(0.0, (w - self.w).max(0.0)), y: (self.y + dy).clamp(0.0, (h - self.h).max(0.0)), ..self },
            Hold::Sides { left, right, top, bottom } => {
                let moved = |on: bool, at: f64, d: f64| if on { at + d } else { at };
                let (x, aw) = between(moved(left, self.x, dx), moved(right, self.x + self.w, dx), w);
                let (y, ah) = between(moved(top, self.y, dy), moved(bottom, self.y + self.h, dy), h);
                Area { x, y, w: aw, h: ah }
            }
            Hold::New => {
                let (x, aw) = between(from.0, to.0, w);
                let (y, ah) = between(from.1, to.1, h);
                Area { x, y, w: aw, h: ah }
            }
        }
    }

    /// Whole logical pixels, for the compositor.
    fn region(self) -> Region {
        let (x, y) = (self.x.floor(), self.y.floor());
        (x as i32, y as i32, ((self.x + self.w).ceil() - x) as i32, ((self.y + self.h).ceil() - y) as i32)
    }
}

/// Places `sizes` in rows inside `bounds`, as large as they fit and never
/// larger than they are.
fn arrange(sizes: &[(f64, f64)], bounds: Area, gap: f64) -> Vec<Area> {
    let mut best: (f64, Vec<Area>) = (0.0, Vec::new());
    for rows in 1..=sizes.len() {
        let each = sizes.len().div_ceil(rows);
        let lines: Vec<&[(f64, f64)]> = sizes.chunks(each).collect();
        let height: f64 = lines.iter().map(|l| l.iter().map(|s| s.1).fold(0.0, f64::max)).sum();
        let gaps = gap * (lines.len() - 1) as f64;
        let mut scale = ((bounds.h - gaps) / height).min(1.0);
        for l in &lines {
            scale = scale.min((bounds.w - gap * (l.len() - 1) as f64) / l.iter().map(|s| s.0).sum::<f64>());
        }
        if scale <= best.0 {
            continue;
        }
        let mut places = Vec::new();
        let mut y = bounds.y + (bounds.h - height * scale - gaps) / 2.0;
        for l in &lines {
            let high = l.iter().map(|s| s.1).fold(0.0, f64::max) * scale;
            let wide = l.iter().map(|s| s.0).sum::<f64>() * scale + gap * (l.len() - 1) as f64;
            let mut x = bounds.x + (bounds.w - wide) / 2.0;
            for (w, h) in l.iter().map(|s| (s.0 * scale, s.1 * scale)) {
                places.push(Area { x, y: y + (high - h) / 2.0, w, h });
                x += w + gap;
            }
            y += high + gap;
        }
        best = (scale, places);
    }
    best.1
}

// ---- pictures ------------------------------------------------------------------

fn texture(f: &Frame) -> gdk::Texture {
    pixels(f.width, f.height, glib::Bytes::from(&f.data))
}

fn pixels(width: usize, height: usize, data: glib::Bytes) -> gdk::Texture {
    gdk::MemoryTexture::new(width as i32, height as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &data, width * 4).upcast()
}

/// The part of `t`, which shows a monitor `screen` large.
fn cut(t: &gdk::Texture, area: Area, screen: (f64, f64)) -> gdk::Texture {
    let (sx, sy) = (t.width() as f64 / screen.0, t.height() as f64 / screen.1);
    let at = |v: f64, most: i32| (v.round() as i32).clamp(0, most);
    let (x1, x2) = (at(area.x * sx, t.width() - 1), at((area.x + area.w) * sx, t.width()));
    let (y1, y2) = (at(area.y * sy, t.height() - 1), at((area.y + area.h) * sy, t.height()));
    let (w, h) = ((x2 - x1).max(1) as usize, (y2 - y1).max(1) as usize);
    let stride = t.width() as usize * 4;
    let mut all = vec![0; stride * t.height() as usize];
    t.download(&mut all, stride);
    let mut part = Vec::with_capacity(w * h * 4);
    for y in y1 as usize..y1 as usize + h {
        let from = y * stride + x1 as usize * 4;
        part.extend_from_slice(&all[from..from + w * 4]);
    }
    pixels(w, h, glib::Bytes::from_owned(part))
}

/// Several monitors in one picture, where they stand; as sharp as the
/// sharpest.
fn together(shots: &[Shot]) -> Option<gdk::Texture> {
    if let [one] = shots {
        return Some(one.plain.clone());
    }
    let left = shots.iter().map(|s| s.place.x).fold(f64::MAX, f64::min);
    let top = shots.iter().map(|s| s.place.y).fold(f64::MAX, f64::min);
    let right = shots.iter().map(|s| s.place.x + s.place.w).fold(f64::MIN, f64::max);
    let bottom = shots.iter().map(|s| s.place.y + s.place.h).fold(f64::MIN, f64::max);
    let sharp = shots.iter().map(|s| s.plain.width() as f64 / s.place.w).fold(1.0, f64::max);
    let (w, h) = (((right - left) * sharp).round() as i32, ((bottom - top) * sharp).round() as i32);
    let mut all = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = gtk::cairo::Context::new(&all).ok()?;
        for s in shots {
            let (tw, th) = (s.plain.width(), s.plain.height());
            let mut data = vec![0; tw as usize * th as usize * 4];
            s.plain.download(&mut data, tw as usize * 4);
            let one = gtk::cairo::ImageSurface::create_for_data(data, gtk::cairo::Format::ARgb32, tw, th, tw * 4).ok()?;
            cr.save().ok()?;
            cr.translate(((s.place.x - left) * sharp).round(), ((s.place.y - top) * sharp).round());
            cr.scale(s.place.w * sharp / tw as f64, s.place.h * sharp / th as f64);
            cr.set_source_surface(&one, 0.0, 0.0).ok()?;
            cr.paint().ok()?;
            cr.restore().ok()?;
        }
    }
    all.flush();
    let stride = all.stride() as usize;
    let data = all.data().ok()?;
    Some(gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from(&*data), stride).upcast())
}

/// A monitor as it was when the key was pressed.
#[derive(Clone)]
struct Shot {
    name: String,
    /// logical, among the monitors
    place: Area,
    plain: gdk::Texture,
    pointer: Option<gdk::Texture>,
}

/// All monitors now, off the main loop; `pointer`: also with the pointer.
async fn shoot(monitors: &[gdk::Monitor], pointer: bool) -> Result<Vec<Shot>, String> {
    let wanted: Vec<(String, Area)> = monitors
        .iter()
        .filter_map(|m| {
            let g = m.geometry();
            Some((m.connector()?.to_string(), Area { x: g.x() as f64, y: g.y() as f64, w: g.width() as f64, h: g.height() as f64 }))
        })
        .collect();
    gio::spawn_blocking(move || {
        let mut camera = Camera::new()?;
        wanted
            .into_iter()
            .map(|(name, place)| {
                let plain = texture(&camera.picture(&name, false)?.upright());
                let pointer = if pointer { Some(texture(&camera.picture(&name, true)?.upright())) } else { None };
                Ok(Shot { name, place, plain, pointer })
            })
            .collect()
    })
    .await
    .unwrap_or_else(|_| Err("the screenshot broke off".into()))
}

// ---- windows -------------------------------------------------------------------

/// A window that can be taken by itself.
#[derive(Clone, Debug, PartialEq)]
struct Win {
    id: u64,
    title: String,
    output: String,
    area: Area,
    focused: i64,
}

/// The windows in sight in what window-rules/list-views says, the last used
/// one first. `size` tells how large a monitor is.
fn in_sight(views: &Value, size: impl Fn(&str) -> Option<(f64, f64)>) -> Vec<Win> {
    let mut all: Vec<Win> = views
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["role"] == "toplevel" && v["mapped"] == true && v["minimized"] != true)
        .filter_map(|v| {
            let n = |k: &str| v["geometry"][k].as_f64();
            let area = Area { x: n("x")?, y: n("y")?, w: n("width")?, h: n("height")? };
            let output = v["output-name"].as_str()?.to_string();
            let (w, h) = size(&output)?;
            // on another workspace: beside the monitor
            let seen = area.x < w && area.y < h && area.x + area.w > 0.0 && area.y + area.h > 0.0 && area.w > 0.0 && area.h > 0.0;
            seen.then(|| Win { id: v["id"].as_u64().unwrap_or(0), title: v["title"].as_str().unwrap_or("").to_string(), output, area, focused: v["last-focus-timestamp"].as_i64().unwrap_or(0) })
        })
        .collect();
    all.sort_by_key(|w| std::cmp::Reverse(w.focused));
    all
}

/// The window by itself, from the splash-capture plugin.
fn portrait(id: u64) -> Option<gdk::Texture> {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = glib::user_runtime_dir().join(format!("splash-window-{}-{n}", std::process::id()));
    let r = wayfire::call("splash-capture/window", json!({ "id": id, "path": path.to_string_lossy() }))?;
    let data = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    let (w, h) = (r["width"].as_u64()? as usize, r["height"].as_u64()? as usize);
    let data = data.ok().filter(|d| d.len() == w * h * 4)?;
    Some(pixels(w, h, glib::Bytes::from_owned(data)))
}

/// Without the plugin: what the monitor shows there, also what lies over it.
fn from_shot(w: &Win, shots: &[Shot]) -> Option<gdk::Texture> {
    let s = shots.iter().find(|s| s.name == w.output)?;
    let right = (w.area.x + w.area.w).min(s.place.w);
    let bottom = (w.area.y + w.area.h).min(s.place.h);
    let (x, y) = (w.area.x.max(0.0), w.area.y.max(0.0));
    Some(cut(&s.plain, Area { x, y, w: right - x, h: bottom - y }, (s.place.w, s.place.h)))
}

/// The windows in sight, with their pictures.
async fn windows(shots: &[Shot]) -> Vec<(Win, gdk::Texture)> {
    let sizes: Vec<(String, (f64, f64))> = shots.iter().map(|s| (s.name.clone(), (s.place.w, s.place.h))).collect();
    let shots = shots.to_vec();
    gio::spawn_blocking(move || {
        let views = wayfire::call("window-rules/list-views", json!({})).unwrap_or_default();
        let all = in_sight(&views, |n| sizes.iter().find(|s| s.0 == n).map(|s| s.1));
        all.into_iter()
            .filter_map(|w| {
                let t = portrait(w.id).or_else(|| from_shot(&w, &shots))?;
                Some((w, t))
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

// ---- icons -----------------------------------------------------------------------

/// Icons the theme has not, or only small: those look coarse at this size.
#[derive(Clone, Copy)]
enum Glyph {
    Area,
    Screen,
    Window,
    Pointer,
}

fn glyph(what: Glyph) -> gtk::Widget {
    let size = if matches!(what, Glyph::Pointer) { 16 } else { 32 };
    let d = gtk::DrawingArea::builder().content_width(size).content_height(size).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    d.set_draw_func(move |d, cr, _, _| {
        let c = d.color();
        cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
        cr.set_line_width(2.0);
        // cairo keeps what went wrong to itself
        let _ = draw_glyph(cr, what);
    });
    d.upcast()
}

fn draw_glyph(cr: &gtk::cairo::Context, what: Glyph) -> Result<(), gtk::cairo::Error> {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    let rounded = |x: f64, y: f64, w: f64, h: f64, r: f64| {
        cr.new_sub_path();
        cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
        cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
        cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
        cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
        cr.close_path();
    };
    match what {
        // a frame with something to hold at its corners
        Glyph::Area => {
            for (x, y) in [(4.0, 5.0), (28.0, 5.0), (4.0, 27.0), (28.0, 27.0)] {
                cr.new_sub_path();
                cr.arc(x, y, 2.5, 0.0, TAU);
            }
            cr.stroke()?;
            cr.set_dash(&[4.0, 2.0], 0.0);
            for (a, b) in [((8.0, 5.0), (24.0, 5.0)), ((8.0, 27.0), (24.0, 27.0)), ((4.0, 8.0), (4.0, 24.0)), ((28.0, 8.0), (28.0, 24.0))] {
                cr.move_to(a.0, a.1);
                cr.line_to(b.0, b.1);
                cr.stroke()?;
            }
        }
        Glyph::Screen => {
            rounded(2.0, 4.0, 28.0, 20.0, 4.0);
            cr.stroke()?;
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.move_to(11.0, 28.0);
            cr.line_to(21.0, 28.0);
            cr.stroke()?;
        }
        // one before the other
        Glyph::Window => {
            cr.save()?;
            cr.rectangle(0.0, 0.0, 32.0, 32.0);
            rounded(9.0, 11.0, 22.0, 17.0, 3.0);
            cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
            cr.clip();
            rounded(2.0, 4.0, 21.0, 17.0, 3.0);
            cr.stroke()?;
            cr.restore()?;
            rounded(9.0, 11.0, 21.0, 17.0, 3.0);
            cr.stroke()?;
        }
        Glyph::Pointer => {
            for (i, (x, y)) in [(3.5, 1.5), (3.5, 13.2), (6.4, 10.5), (8.3, 14.8), (10.4, 13.9), (8.5, 9.7), (12.5, 9.5)].into_iter().enumerate() {
                if i == 0 { cr.move_to(x, y) } else { cr.line_to(x, y) }
            }
            cr.close_path();
            cr.fill()?;
        }
    }
    Ok(())
}

// ---- what is laid over a monitor -------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Area,
    Screen,
    Window,
}

#[derive(Clone)]
struct Thumb {
    id: u64,
    title: String,
    texture: gdk::Texture,
    at: Area,
}

/// A mark on what is taken.
struct Drawn {
    /// the window it is on; else it is on the screen
    on: Option<u64>,
    /// counts on over all monitors
    turn: u32,
    mark: Mark,
    /// as it was painted the last time
    node: RefCell<Option<gsk::RenderNode>>,
}

/// What draws, on every monitor.
#[derive(Default)]
struct Pen {
    on: Cell<bool>,
    tool: Cell<Tool>,
    /// which of markup::COLORS
    color: Cell<usize>,
    turn: Cell<u32>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Stage {
        pub(super) plain: RefCell<Option<gdk::Texture>>,
        pub(super) pointer: RefCell<Option<gdk::Texture>>,
        pub(super) show_pointer: Cell<bool>,
        pub(super) mode: Cell<Mode>,
        pub(super) area: Cell<Option<Area>>,
        /// this monitor is the one that is taken
        pub(super) chosen: Cell<bool>,
        pub(super) thumbs: RefCell<Vec<Thumb>>,
        pub(super) window: Cell<Option<u64>>,
        pub(super) hover: Cell<Option<u64>>,
        pub(super) held: Cell<Option<(Hold, Area)>>,
        pub(super) pen: RefCell<Rc<Pen>>,
        pub(super) marks: RefCell<Vec<Drawn>>,
        /// the last of them follows the pointer
        pub(super) drawing: Cell<bool>,
        /// a film has none
        pub(super) no_marks: Cell<bool>,
        /// what a block takes its colour from
        pub(super) pixels: RefCell<Option<(Option<u64>, Rc<Pixels>)>>,
        /// all of what lies over this and fades
        pub(super) over: glib::WeakRef<gtk::Widget>,
        /// glass that lies over this, and how round it is
        pub(super) glass: RefCell<Vec<(glib::WeakRef<gtk::Widget>, f32)>>,
        /// the panel, making way
        pub(super) moving: RefCell<Option<adw::TimedAnimation>>,
        /// told when a mark is there
        pub(super) marked: RefCell<Option<Box<dyn Fn()>>>,
        /// told when something here is chosen
        pub(super) touched: RefCell<Option<Box<dyn Fn()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Stage {
        const NAME: &'static str = "SplashScreenshotStage";
        type Type = super::Stage;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Stage {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().hands();
        }
    }

    impl WidgetImpl for Stage {
        fn size_allocate(&self, w: i32, h: i32, _: i32) {
            self.obj().place_thumbs(w as f64, h as f64);
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
            self.obj().draw_glass(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct Stage(ObjectSubclass<imp::Stage>) @extends gtk::Widget;
}

/// How far out of focus things are behind glass: as Wayfire does it.
const BLUR: f32 = 48.0;

const DIM: gdk::RGBA = gdk::RGBA::new(0.0, 0.0, 0.0, 0.5);

/// `r` with `width` around it.
fn frame(snapshot: &gtk::Snapshot, r: graphene::Rect, radius: f32, width: f32, color: gdk::RGBA) {
    let r = r.inset_r(-width, -width);
    snapshot.append_border(&gsk::RoundedRect::from_rect(r, radius + if radius > 0.0 { width } else { 0.0 }), &[width; 4], &[color; 4]);
}

impl Stage {
    fn new(shot: &Shot) -> Stage {
        let s: Stage = glib::Object::new();
        s.add_css_class("capture-stage");
        s.set_hexpand(true);
        s.set_vexpand(true);
        s.imp().plain.replace(Some(shot.plain.clone()));
        s.imp().pointer.replace(shot.pointer.clone());
        s
    }

    fn size(&self) -> (f64, f64) {
        (self.width() as f64, self.height() as f64)
    }

    fn touched(&self) {
        if let Some(f) = self.imp().touched.borrow().as_ref() {
            f();
        }
    }

    fn touched_marks(&self) {
        if let Some(f) = self.imp().marked.borrow().as_ref() {
            f();
        }
    }

    /// The picture that is shown: with or without the pointer.
    fn picture(&self) -> Option<gdk::Texture> {
        let i = self.imp();
        let pointer = i.pointer.borrow().clone().filter(|_| i.show_pointer.get());
        pointer.or_else(|| i.plain.borrow().clone())
    }

    fn place_thumbs(&self, w: f64, h: f64) {
        let mut thumbs = self.imp().thumbs.borrow_mut();
        let sizes: Vec<(f64, f64)> = thumbs.iter().map(|t| (t.texture.width() as f64, t.texture.height() as f64)).collect();
        // the titles and the panel are below
        let bounds = Area { x: 60.0, y: 60.0, w: (w - 120.0).max(1.0), h: (h - 60.0 - 310.0).max(1.0) };
        for (t, at) in thumbs.iter_mut().zip(arrange(&sizes, bounds, 40.0)) {
            t.at = at;
        }
    }

    fn set_thumbs(&self, thumbs: Vec<Thumb>) {
        self.imp().thumbs.replace(thumbs);
        let (w, h) = self.size();
        self.place_thumbs(w, h);
        self.queue_draw();
    }

    fn thumb_at(&self, x: f64, y: f64) -> Option<u64> {
        self.imp().thumbs.borrow().iter().find(|t| t.at.has(x, y)).map(|t| t.id)
    }

    /// What is behind the panel, out of focus: it is in the same window, so
    /// the compositor cannot do it. The glass itself is style.css.
    fn draw_glass(&self, snapshot: &gtk::Snapshot) {
        for (w, round) in self.imp().glass.borrow().iter().filter_map(|(w, r)| Some((w.upgrade()?, *r))) {
            let Some(r) = w.compute_bounds(self).filter(|r| w.is_mapped() && r.width() > 0.0) else { continue };
            // it fades in with the panel
            let seen = self.imp().over.upgrade().map_or(1.0, |p| p.opacity());
            snapshot.push_opacity(seen);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(r, round.min(r.height() / 2.0)));
            snapshot.push_blur(BLUR as f64);
            // no more of it than can be seen; its edge stays out of sight
            snapshot.push_clip(&r.inset_r(-2.0 * BLUR, -2.0 * BLUR));
            self.draw(snapshot);
            snapshot.pop();
            snapshot.pop();
            snapshot.pop();
            snapshot.pop();
        }
    }

    /// The panel makes way for an area that is being drawn.
    fn aside(&self, away: bool) {
        let Some(around) = self.imp().over.upgrade() else { return };
        let (panel, me) = (around.clone(), self.downgrade());
        let target = adw::CallbackAnimationTarget::new(move |v| {
            panel.set_opacity(v);
            if let Some(s) = me.upgrade() {
                s.queue_draw();
            }
        });
        let a = adw::TimedAnimation::new(&around, around.opacity(), if away { 0.4 } else { 1.0 }, 200, target);
        a.set_easing(adw::Easing::EaseOutQuad);
        if let Some(old) = self.imp().moving.replace(Some(a.clone())) {
            old.pause();
        }
        a.play();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let i = self.imp();
        let (w, h) = self.size();
        let screen = Area { x: 0.0, y: 0.0, w, h }.rect();
        let Some(picture) = self.picture() else { return };
        // style.css: the accent color
        let accent = self.color();
        if i.mode.get() != Mode::Window {
            snapshot.append_scaled_texture(&picture, gsk::ScalingFilter::Linear, &screen);
            self.draw_marks(snapshot, None);
        }
        match i.mode.get() {
            Mode::Area => {
                let Some(a) = i.area.get() else {
                    snapshot.append_color(&DIM, &screen);
                    return;
                };
                let (r, b) = (a.x + a.w, a.y + a.h);
                for part in [Area { x: 0.0, y: 0.0, w, h: a.y }, Area { x: 0.0, y: b, w, h: h - b }, Area { x: 0.0, y: a.y, w: a.x, h: a.h }, Area { x: r, y: a.y, w: w - r, h: a.h }] {
                    snapshot.append_color(&DIM, &part.rect());
                }
                frame(snapshot, a.rect(), 0.0, 2.0, gdk::RGBA::WHITE);
                for (x, y) in [(a.x, a.y), (r, a.y), (a.x, b), (r, b)] {
                    let knob = gsk::RoundedRect::from_rect(graphene::Rect::new(x as f32 - 7.0, y as f32 - 7.0, 14.0, 14.0), 7.0);
                    snapshot.append_outset_shadow(&knob, &gdk::RGBA::new(0.0, 0.0, 0.0, 0.4), 0.0, 1.0, 0.0, 4.0);
                    snapshot.push_rounded_clip(&knob);
                    snapshot.append_color(&gdk::RGBA::WHITE, knob.bounds());
                    snapshot.pop();
                }
            }
            Mode::Screen => {
                if i.chosen.get() {
                    frame(snapshot, screen.inset_r(4.0, 4.0), 0.0, 4.0, accent);
                } else {
                    snapshot.append_color(&DIM, &screen);
                }
            }
            Mode::Window => {
                // the screen, out of focus
                snapshot.push_clip(&screen);
                snapshot.push_blur(40.0);
                snapshot.append_scaled_texture(&picture, gsk::ScalingFilter::Linear, &screen.inset_r(-80.0, -80.0));
                snapshot.pop();
                snapshot.append_color(&gdk::RGBA::new(0.08, 0.08, 0.09, 0.72), &screen);
                snapshot.pop();
                for t in i.thumbs.borrow().iter() {
                    let r = t.at.rect();
                    snapshot.append_outset_shadow(&gsk::RoundedRect::from_rect(r, 12.0), &gdk::RGBA::new(0.0, 0.0, 0.0, 0.45), 0.0, 6.0, 0.0, 18.0);
                    snapshot.append_scaled_texture(&t.texture, gsk::ScalingFilter::Trilinear, &r);
                    self.draw_marks(snapshot, Some(t.id));
                    let (on, over) = (i.window.get() == Some(t.id), i.hover.get() == Some(t.id));
                    if on || over {
                        frame(snapshot, r.inset_r(-3.0, -3.0), 14.0, 4.0, if on { accent } else { gdk::RGBA::new(1.0, 1.0, 1.0, 0.35) });
                    }
                    let l = self.create_pango_layout(Some(&t.title));
                    l.set_width((t.at.w.max(120.0) * pango::SCALE as f64) as i32);
                    l.set_ellipsize(pango::EllipsizeMode::End);
                    l.set_alignment(pango::Alignment::Center);
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new((t.at.x + (t.at.w - t.at.w.max(120.0)) / 2.0) as f32, (t.at.y + t.at.h + 12.0) as f32));
                    snapshot.append_layout(&l, &gdk::RGBA::WHITE);
                    snapshot.restore();
                }
                if i.thumbs.borrow().is_empty() {
                    let l = self.create_pango_layout(Some("No windows here"));
                    let (lw, _) = l.pixel_size();
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new((w as f32 - lw as f32) / 2.0, h as f32 / 2.0 - 60.0));
                    snapshot.append_layout(&l, &gdk::RGBA::new(1.0, 1.0, 1.0, 0.7));
                    snapshot.restore();
                }
            }
        }
    }

    // ---- marks ----

    /// Where what is drawn on begins, and how large a pixel of it is here.
    fn ground(&self, on: Option<u64>) -> Option<(f64, f64, f64)> {
        let Some(id) = on else { return Some((0.0, 0.0, 1.0)) };
        let thumbs = self.imp().thumbs.borrow();
        let t = thumbs.iter().find(|t| t.id == id)?;
        Some((t.at.x, t.at.y, t.at.w / t.texture.width() as f64))
    }

    fn draw_marks(&self, snapshot: &gtk::Snapshot, on: Option<u64>) {
        let i = self.imp();
        let marks = i.marks.borrow();
        let mut here = marks.iter().filter(|m| m.on == on).peekable();
        let Some((x, y, scale)) = self.ground(on).filter(|_| !i.no_marks.get() && here.peek().is_some()) else { return };
        if let Some(t) = i.thumbs.borrow().iter().find(|t| Some(t.id) == on) {
            snapshot.push_clip(&t.at.rect());
        }
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x as f32, y as f32));
        snapshot.scale(scale as f32, scale as f32);
        for m in here {
            let mut node = m.node.borrow_mut();
            if node.is_none() {
                let own = gtk::Snapshot::new();
                let (x, y, w, h) = m.mark.bounds();
                let cr = own.append_cairo(&Area { x, y, w, h }.rect());
                let _ = m.mark.draw(&cr);
                drop(cr);
                *node = own.to_node();
            }
            if let Some(n) = node.as_ref() {
                snapshot.append_node(n);
            }
        }
        snapshot.restore();
        if on.is_some() {
            snapshot.pop();
        }
    }

    /// A mark begins; false: there is nothing to draw on.
    fn put(&self, x: f64, y: f64) -> bool {
        let i = self.imp();
        let on = match i.mode.get() {
            Mode::Window => match self.thumb_at(x, y) {
                None => return false,
                on => on,
            },
            _ => None,
        };
        let Some((left, top, scale)) = self.ground(on) else { return false };
        let pen = i.pen.borrow().clone();
        pen.turn.set(pen.turn.get() + 1);
        let mut mark = Mark::new(pen.tool.get(), markup::COLORS[pen.color.get()].1, 1.0 / scale, ((x - left) / scale, (y - top) / scale));
        // one that is taken back is counted again
        mark.number = 1 + i.marks.borrow().iter().filter(|m| m.on == on && m.mark.tool == Tool::Number).count();
        i.marks.borrow_mut().push(Drawn { on, turn: pen.turn.get(), mark, node: RefCell::default() });
        i.drawing.set(true);
        self.aside(true);
        true
    }

    /// A pen was here on its way.
    fn pass(&self, at: (f64, f64)) {
        let mut marks = self.imp().marks.borrow_mut();
        let Some(m) = marks.last_mut().filter(|m| matches!(m.mark.tool, Tool::Pen | Tool::Highlighter)) else { return };
        let Some((left, top, scale)) = self.ground(m.on) else { return };
        m.mark.pull(((at.0 - left) / scale, (at.1 - top) / scale));
    }

    fn pull_mark(&self, to: (f64, f64)) {
        let i = self.imp();
        let Some((on, tool)) = i.marks.borrow().last().map(|m| (m.on, m.mark.tool)) else { return };
        let Some((left, top, scale)) = self.ground(on) else { return };
        let pixels = (tool == Tool::Blocks).then(|| self.pixels(on)).flatten();
        let mut marks = i.marks.borrow_mut();
        let m = marks.last_mut().expect("just seen");
        m.mark.pull(((to.0 - left) / scale, (to.1 - top) / scale));
        if let Some(p) = pixels {
            let each = if on.is_some() { 1.0 } else { p.0 };
            m.mark.color = p.1.average(m.mark.covers(), each);
        }
        m.node.replace(None);
        drop(marks);
        self.queue_draw();
    }

    /// Of the window or the screen, and how many there are to one on it.
    fn pixels(&self, on: Option<u64>) -> Option<(f64, Rc<Pixels>)> {
        let i = self.imp();
        let t = match on {
            None => i.plain.borrow().clone(),
            on => i.thumbs.borrow().iter().find(|t| Some(t.id) == on).map(|t| t.texture.clone()),
        }?;
        let mut kept = i.pixels.borrow_mut();
        if kept.as_ref().is_none_or(|k| k.0 != on) {
            *kept = Some((on, Rc::new(Pixels::of(&t))));
        }
        kept.as_ref().map(|k| (t.width() as f64 / self.size().0, k.1.clone()))
    }

    /// What goes into the picture of this window, or of the screen.
    fn marks(&self, on: Option<u64>) -> Vec<Mark> {
        self.imp().marks.borrow().iter().filter(|m| m.on == on).map(|m| m.mark.clone()).collect()
    }

    // ---- the pointer ----

    fn hands(&self) {
        let motion = gtk::EventControllerMotion::new();
        let me = self.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(s) = me.upgrade() {
                s.over(x, y);
            }
        });
        let me = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(s) = me.upgrade() {
                s.imp().hover.set(None);
                s.queue_draw();
            }
        });
        self.add_controller(motion);
        let drag = gtk::GestureDrag::new();
        let me = self.downgrade();
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(s) = me.upgrade() {
                s.press(x, y);
            }
        });
        let me = self.downgrade();
        drag.connect_drag_update(move |g, dx, dy| {
            if let (Some(s), Some(from)) = (me.upgrade(), g.start_point()) {
                // GTK tells one place for every picture; a pen went by all
                // of these (this covers the whole window: the same places)
                if s.imp().drawing.get() {
                    for t in g.current_event().map(|e| e.history()).unwrap_or_default() {
                        if t.flags().contains(gdk::AxisFlags::X | gdk::AxisFlags::Y) {
                            s.pass((t.axes()[gdk::ffi::GDK_AXIS_X as usize], t.axes()[gdk::ffi::GDK_AXIS_Y as usize]));
                        }
                    }
                }
                s.pull(from, (from.0 + dx, from.1 + dy));
            }
        });
        let me = self.downgrade();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(s) = me.upgrade() {
                s.let_go();
            }
        });
        self.add_controller(drag);
    }

    fn over(&self, x: f64, y: f64) {
        let i = self.imp();
        if i.held.get().is_some() {
            return;
        }
        let cursor = match i.mode.get() {
            Mode::Area | Mode::Screen if i.pen.borrow().on.get() => "crosshair",
            Mode::Area => match i.area.get().map_or(Hold::New, |a| a.hold(x, y)) {
                Hold::New => "crosshair",
                Hold::Whole => "move",
                Hold::Sides { left, right, top, bottom } => match (left, right, top, bottom) {
                    (true, _, true, _) | (_, true, _, true) => "nwse-resize",
                    (true, _, _, true) | (_, true, true, _) => "nesw-resize",
                    (true, ..) | (_, true, ..) => "ew-resize",
                    _ => "ns-resize",
                },
            },
            Mode::Screen => "pointer",
            Mode::Window => {
                let t = self.thumb_at(x, y);
                if i.hover.replace(t) != t {
                    self.queue_draw();
                }
                let draws = i.pen.borrow().on.get();
                if t.is_none() { "default" } else if draws { "crosshair" } else { "pointer" }
            }
        };
        self.set_cursor_from_name(Some(cursor));
    }

    fn press(&self, x: f64, y: f64) {
        let i = self.imp();
        let draws = i.pen.borrow().on.get() && self.put(x, y);
        match i.mode.get() {
            Mode::Area if draws => {}
            Mode::Area => {
                let a = i.area.get().unwrap_or_default();
                let hold = i.area.get().map_or(Hold::New, |a| a.hold(x, y));
                i.held.set(Some((hold, a)));
                self.aside(true);
            }
            Mode::Screen => {
                self.touched();
                i.chosen.set(true);
            }
            Mode::Window => {
                let Some(id) = self.thumb_at(x, y) else { return };
                self.touched();
                i.window.set(Some(id));
            }
        }
        self.queue_draw();
    }

    fn pull(&self, from: (f64, f64), to: (f64, f64)) {
        let i = self.imp();
        if i.drawing.get() {
            return self.pull_mark(to);
        }
        let Some((hold, a)) = i.held.get() else { return };
        let new = a.dragged(hold, from, to, self.size());
        if hold == Hold::New && new.w < LEAST && new.h < LEAST {
            return;
        }
        if i.area.get().is_none() {
            // it was on another monitor
            self.touched();
        }
        i.area.set(Some(new));
        self.queue_draw();
    }

    fn let_go(&self) {
        let i = self.imp();
        if i.drawing.replace(false) {
            i.marks.borrow_mut().pop_if(|m| !m.mark.counts());
            self.aside(false);
            self.touched_marks();
            return self.queue_draw();
        }
        let Some((_, before)) = i.held.take() else { return };
        self.aside(false);
        if let Some(a) = i.area.get().filter(|a| a.w < LEAST || a.h < LEAST) {
            // squeezed to nothing
            i.area.set(Some(if before.w >= LEAST { before } else { Area { w: a.w.max(LEAST), h: a.h.max(LEAST), ..a } }));
        }
        self.queue_draw();
    }
}

// ---- files -----------------------------------------------------------------------

fn folder(kind: glib::UserDirectory, fallback: &str, name: &str) -> PathBuf {
    glib::user_special_dir(kind).unwrap_or_else(|| glib::home_dir().join(fallback)).join(name)
}

/// `Screenshot From 2026-12-23 18-40-12` in `dir`, with a number when there is
/// one already; without an ending.
fn name(dir: &Path, what: &str, when: &str) -> PathBuf {
    let taken = |n: &str| ["png", "webm", "mp4"].iter().any(|e| dir.join(format!("{n}.{e}")).exists());
    let first = format!("{what} From {when}");
    let n = std::iter::once(first.clone()).chain((1..).map(|i| format!("{first}-{i}"))).find(|n| !taken(n));
    dir.join(n.expect("numbers go on"))
}

fn now() -> String {
    glib::DateTime::now_local().and_then(|t| t.format("%Y-%m-%d %H-%M-%S")).map(|s| s.to_string()).unwrap_or_default()
}

// ---- the panel ---------------------------------------------------------------------

/// The question on the screen.
struct Session {
    shots: Vec<Shot>,
    layers: Vec<(gtk::ApplicationWindow, Stage)>,
    modes: Vec<(Mode, gtk::ToggleButton)>,
    film: gtk::ToggleButton,
    photo: gtk::ToggleButton,
    pointer: gtk::ToggleButton,
    computer: gtk::ToggleButton,
    microphone: gtk::ToggleButton,
    draw: gtk::ToggleButton,
    /// the tools, in a bar of their own
    bar: gtk::Box,
    tools: Vec<(Tool, gtk::ToggleButton)>,
    colors: Vec<gtk::ToggleButton>,
    undo: gtk::Button,
    pen: Rc<Pen>,
    take: gtk::Button,
    thumbs: Cell<bool>,
}

impl Session {
    fn mode(&self) -> Mode {
        self.modes.iter().find(|m| m.1.is_active()).map_or(Mode::Area, |m| m.0)
    }

    fn sound(&self) -> Sound {
        Sound { computer: self.computer.is_active(), microphone: self.microphone.is_active() }
    }

    /// The last mark goes.
    fn undo(&self) {
        let last = self.layers.iter().filter_map(|l| l.1.imp().marks.borrow().last().map(|m| (m.turn, &l.1))).max_by_key(|m| m.0);
        if let Some((_, st)) = last.filter(|l| !l.1.imp().drawing.get()) {
            st.imp().marks.borrow_mut().pop();
            st.queue_draw();
        }
        self.count();
    }

    fn count(&self) {
        self.undo.set_sensitive(self.layers.iter().any(|l| !l.1.imp().marks.borrow().is_empty()));
    }

    fn close(&self) {
        self.layers.iter().for_each(|l| l.0.destroy());
    }
}

pub struct Screenshots {
    app: adw::Application,
    session: RefCell<Option<Rc<Session>>>,
    /// a picture of the screen is being taken
    busy: Cell<bool>,
    pub recorder: Rc<Recorder>,
    // as it was the last time
    mode: Cell<Mode>,
    area: RefCell<Option<(String, Area)>>,
    show_pointer: Cell<bool>,
    sound: Cell<Sound>,
    tool: Cell<Tool>,
    color: Cell<usize>,
    monitors: Box<dyn Fn() -> Vec<gdk::Monitor>>,
    me: Weak<Screenshots>,
}

impl Screenshots {
    /// `monitors`: the primary first.
    pub fn new(app: &adw::Application, monitors: impl Fn() -> Vec<gdk::Monitor> + 'static) -> Rc<Screenshots> {
        // what the notifications do
        for (name, show) in [("open-capture", false), ("show-capture", true)] {
            let a = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            a.connect_activate(move |_, path| {
                let Some(path) = path.and_then(|p| p.get::<String>()) else { return };
                let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
                let said = move |r: Result<(), glib::Error>| {
                    if let Err(e) = r {
                        eprintln!("splash-shell: cannot open {path}: {e}");
                    }
                };
                if show {
                    launcher.open_containing_folder(gtk::Window::NONE, gio::Cancellable::NONE, said);
                } else {
                    launcher.launch(gtk::Window::NONE, gio::Cancellable::NONE, said);
                }
            });
            app.add_action(&a);
        }
        Rc::new_cyclic(|me| Screenshots {
            app: app.clone(),
            session: RefCell::default(),
            busy: Cell::default(),
            recorder: Rc::default(),
            mode: Cell::default(),
            area: RefCell::default(),
            show_pointer: Cell::default(),
            // the microphone only when it is asked for
            sound: Cell::new(Sound { computer: true, microphone: false }),
            tool: Cell::default(),
            color: Cell::default(),
            monitors: Box::new(monitors),
            me: me.clone(),
        })
    }

    fn say(&self, title: &str, body: &str, file: Option<(&Path, bool)>) {
        let n = gio::Notification::new(title);
        n.set_body(Some(body));
        if let Some((path, picture)) = file {
            let target = path.to_string_lossy().to_variant();
            n.set_default_action_and_target_value("app.open-capture", Some(&target));
            n.add_button_with_target_value("Show in Files", "app.show-capture", Some(&target));
            if picture {
                n.set_icon(&gio::FileIcon::new(&gio::File::for_path(path)));
            } else {
                n.set_icon(&gio::ThemedIcon::new("camera-video-symbolic"));
            }
        }
        self.app.send_notification(None, &n);
    }

    fn failed(&self, what: &str, why: &str) {
        eprintln!("splash-shell: {what}: {why}");
        self.say(what, why, None);
    }

    /// Print, or Ctrl+Alt+Shift+R with `film`: which also ends a recording.
    pub fn open(&self, film: bool) {
        if film && self.recorder.active() {
            self.recorder.stop();
            return;
        }
        if let Some(s) = self.session.borrow().as_ref() {
            if film { &s.film } else { &s.photo }.set_active(true);
            return;
        }
        if self.busy.replace(true) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        glib::spawn_future_local(async move {
            let monitors = (me.monitors)();
            let shots = shoot(&monitors, true).await;
            me.busy.set(false);
            match shots {
                Ok(shots) if !shots.is_empty() => me.ask(&monitors, shots, film),
                Ok(_) => me.failed("No Screenshot", "There is no monitor."),
                Err(e) => me.failed("No Screenshot", &e),
            }
        });
    }

    fn ask(self: &Rc<Self>, monitors: &[gdk::Monitor], shots: Vec<Shot>, film: bool) {
        let layers: Vec<(gtk::ApplicationWindow, Stage)> = shots
            .iter()
            .filter_map(|s| {
                let monitor = monitors.iter().find(|m| m.connector().as_deref() == Some(s.name.as_str()))?;
                Some((layer(&self.app, monitor, "splash-screenshot"), Stage::new(s)))
            })
            .collect();
        let Some((window, stage)) = layers.first() else { return };

        // ---- the panel, GNOME's
        let kind = |icon: gtk::Widget, text: &str, tip: &str| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
            b.append(&icon);
            b.append(&gtk::Label::new(Some(text)));
            gtk::ToggleButton::builder().child(&b).tooltip_text(tip).css_classes(["flat", "capture-kind"]).build()
        };
        let modes = vec![
            (Mode::Area, kind(glyph(Glyph::Area), "Selection", "Area (S)")),
            (Mode::Screen, kind(glyph(Glyph::Screen), "Screen", "Screen (C)")),
            (Mode::Window, kind(glyph(Glyph::Window), "Window", "Window (W)")),
        ];
        let kinds = gtk::Box::builder().spacing(12).homogeneous(true).build();
        for (i, (_, b)) in modes.iter().enumerate() {
            if i > 0 {
                b.set_group(Some(&modes[0].1));
            }
            kinds.append(b);
        }
        let round = |icon: &str, tip: &str| gtk::ToggleButton::builder().icon_name(icon).tooltip_text(tip).css_classes(["flat", "capture-option"]).valign(gtk::Align::Center).build();
        let photo = round("camera-photo-symbolic", "Screenshot (V)");
        let video = round("camera-video-symbolic", "Screen Recording (V)");
        video.set_group(Some(&photo));
        let which = gtk::Box::builder().spacing(3).halign(gtk::Align::Start).valign(gtk::Align::Center).css_classes(["capture-switch"]).build();
        which.append(&photo);
        which.append(&video);
        let take = gtk::Button::builder().css_classes(["capture-take"]).child(&gtk::Box::builder().css_classes(["core"]).build()).valign(gtk::Align::Center).halign(gtk::Align::Center).build();
        let pointer = round("", "Show Pointer (P)");
        pointer.set_child(Some(&glyph(Glyph::Pointer)));
        let computer = round("audio-volume-high-symbolic", "Record Computer Sound (A)");
        let microphone = round("audio-input-microphone-symbolic", "Record Microphone (M)");
        let with = gtk::Box::builder().spacing(4).halign(gtk::Align::End).valign(gtk::Align::Center).build();
        let draw = round("document-edit-symbolic", "Draw on the Picture (D)");
        for b in [&computer, &microphone, &draw, &pointer] {
            with.append(b);
        }
        let below = gtk::CenterBox::new();
        below.set_start_widget(Some(&which));
        below.set_center_widget(Some(&take));
        below.set_end_widget(Some(&with));
        let panel = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).css_classes(["frosted-glass", "capture-panel"]).build();
        panel.append(&kinds);
        panel.append(&below);
        let close = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text("Close (Esc)").css_classes(["circular", "frosted-glass", "capture-close"]).halign(gtk::Align::End).valign(gtk::Align::Start).build();
        let with_close = gtk::Overlay::builder().child(&panel).halign(gtk::Align::Center).build();
        with_close.add_overlay(&close);

        // ---- what draws
        let painted = |size: i32, f: Box<dyn Fn(&gtk::DrawingArea, &gtk::cairo::Context)>| {
            let d = gtk::DrawingArea::builder().content_width(size).content_height(size).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
            d.set_draw_func(move |d, cr, _, _| f(d, cr));
            d
        };
        let bar = gtk::Box::builder().spacing(4).halign(gtk::Align::Center).visible(false).css_classes(["frosted-glass", "capture-bar"]).build();
        let names = [
            (Tool::Bar, "Black Bar (1)"),
            (Tool::Blocks, "Pixelate (2)"),
            (Tool::Pen, "Pen (3)"),
            (Tool::Highlighter, "Highlighter (4)"),
            (Tool::Arrow, "Arrow (5)"),
            (Tool::Box, "Box (6)"),
            (Tool::Number, "Number (7)"),
        ];
        let tools: Vec<(Tool, gtk::ToggleButton)> = names
            .into_iter()
            .map(|(tool, tip)| {
                let b = round("", tip);
                b.set_child(Some(&painted(16, Box::new(move |d, cr| {
                    let c = d.color();
                    cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
                    let _ = markup::icon(cr, tool);
                }))));
                bar.append(&b);
                (tool, b)
            })
            .collect();
        let line = || gtk::Separator::builder().orientation(gtk::Orientation::Vertical).build();
        bar.append(&line());
        let colors: Vec<gtk::ToggleButton> = markup::COLORS
            .into_iter()
            .map(|(name, color)| {
                let b = round("", name);
                b.add_css_class("capture-color");
                b.set_child(Some(&painted(18, Box::new(move |_, cr| {
                    let _ = markup::swatch(cr, color);
                }))));
                bar.append(&b);
                b
            })
            .collect();
        bar.append(&line());
        let undo = gtk::Button::builder().icon_name("edit-undo-symbolic").tooltip_text("Undo (Ctrl+Z)").sensitive(false).css_classes(["flat", "capture-option"]).build();
        bar.append(&undo);
        tools.iter().skip(1).for_each(|t| t.1.set_group(Some(&tools[0].1)));
        colors.iter().skip(1).for_each(|c| c.set_group(Some(&colors[0])));
        let pen = Rc::new(Pen::default());

        let around = gtk::Box::builder().orientation(gtk::Orientation::Vertical).halign(gtk::Align::Center).valign(gtk::Align::End).margin_bottom(48).build();
        around.append(&bar);
        around.append(&with_close);
        let glass = |w: &gtk::Widget, round: f32| (w.downgrade(), round);
        stage.imp().glass.replace(vec![glass(panel.upcast_ref(), 32.0), glass(close.upcast_ref(), 99.0), glass(bar.upcast_ref(), 99.0)]);
        stage.imp().over.set(Some(around.upcast_ref()));

        let s = Rc::new(Session { shots, layers: layers.clone(), modes, film: video, photo, pointer, computer, microphone, draw, bar, tools, colors, undo, pen, take: take.clone(), thumbs: Cell::new(false) });

        // ---- as it was the last time
        let old = self.area.borrow().clone();
        for (n, ((window, st), shot)) in s.layers.iter().zip(&s.shots).enumerate() {
            let over = gtk::Overlay::builder().child(st).build();
            if n == 0 {
                over.add_overlay(&around);
            }
            window.set_child(Some(&over));
            st.imp().chosen.set(n == 0);
            st.imp().pen.replace(s.pen.clone());
            let weak = Rc::downgrade(&s);
            st.imp().marked.replace(Some(Box::new(move || {
                if let Some(s) = weak.upgrade() {
                    s.count();
                }
            })));
            let (w, h) = (shot.place.w, shot.place.h);
            st.imp().area.set(match &old {
                Some((name, a)) if *name == shot.name && a.x + a.w <= w && a.y + a.h <= h => Some(*a),
                // the monitor of the last one is gone, or it is smaller now
                Some((name, _)) if s.shots.iter().any(|x| x.name == *name) && *name != shot.name => None,
                _ if n == 0 => Some(Area { x: (w / 4.0).round(), y: (h / 4.0).round(), w: (w / 2.0).round(), h: (h / 2.0).round() }),
                _ => None,
            });
            // one area, one monitor, one window: not one on each
            let all: Vec<glib::WeakRef<Stage>> = s.layers.iter().map(|l| l.1.downgrade()).collect();
            st.imp().touched.replace(Some(Box::new(move || {
                for (i, other) in all.iter().enumerate().filter_map(|(i, o)| Some((i, o.upgrade()?))) {
                    if i == n {
                        continue;
                    }
                    let o = other.imp();
                    match o.mode.get() {
                        Mode::Area => o.area.set(None),
                        Mode::Screen => o.chosen.set(false),
                        Mode::Window => o.window.set(None),
                    }
                    other.queue_draw();
                }
            })));
        }
        if !s.layers.iter().any(|l| l.1.imp().area.get().is_some()) {
            let (w, h) = (s.shots[0].place.w, s.shots[0].place.h);
            stage.imp().area.set(Some(Area { x: (w / 4.0).round(), y: (h / 4.0).round(), w: (w / 2.0).round(), h: (h / 2.0).round() }));
        }
        if film { &s.film } else { &s.photo }.set_active(true);
        s.pointer.set_active(self.show_pointer.get());
        s.computer.set_active(self.sound.get().computer);
        s.microphone.set_active(self.sound.get().microphone);

        s.tools.iter().find(|t| t.0 == self.tool.get()).expect("all are there").1.set_active(true);
        s.colors[self.color.get()].set_active(true);

        // ---- what the buttons and keys do
        for b in s.tools.iter().map(|t| &t.1).chain(&s.colors) {
            let (me, weak) = (self.me.clone(), Rc::downgrade(&s));
            b.connect_toggled(move |b| {
                if let (true, Some(me), Some(s)) = (b.is_active(), me.upgrade(), weak.upgrade()) {
                    me.refresh(&s);
                }
            });
        }
        let weak = Rc::downgrade(&s);
        s.undo.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.undo();
            }
        });
        for (_, b) in &s.modes {
            let (me, weak) = (self.me.clone(), Rc::downgrade(&s));
            b.connect_toggled(move |b| {
                if let (true, Some(me), Some(s)) = (b.is_active(), me.upgrade(), weak.upgrade()) {
                    me.refresh(&s);
                }
            });
        }
        for b in [&s.film, &s.pointer, &s.computer, &s.microphone, &s.draw] {
            let (me, weak) = (self.me.clone(), Rc::downgrade(&s));
            b.connect_toggled(move |_| {
                if let (Some(me), Some(s)) = (me.upgrade(), weak.upgrade()) {
                    me.refresh(&s);
                }
            });
        }
        let me = self.me.clone();
        take.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.take();
            }
        });
        let me = self.me.clone();
        close.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.dismiss();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        keys.connect_key_pressed(move |_, key, _, mods| match me.upgrade() {
            Some(me) if me.key(key, mods) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        window.add_controller(keys);
        window.set_keyboard_mode(KeyboardMode::Exclusive);

        self.session.replace(Some(s.clone()));
        let mode = if film && self.mode.get() == Mode::Window { Mode::Area } else { self.mode.get() };
        s.modes.iter().find(|m| m.0 == mode).expect("all are there").1.set_active(true);
        self.refresh(&s);
        for (window, _) in &s.layers {
            window.present();
        }
        // the panel comes up from below
        let (panel, behind) = (around.clone(), stage.clone());
        around.set_opacity(0.0);
        let target = adw::CallbackAnimationTarget::new(move |v| {
            panel.set_opacity(v);
            panel.set_margin_bottom(24 + (24.0 * v) as i32);
            behind.queue_draw();
        });
        let a = adw::TimedAnimation::new(&around, 0.0, 1.0, 200, target);
        a.set_easing(adw::Easing::EaseOutCubic);
        a.play();
    }

    /// The pictures follow the buttons.
    fn refresh(&self, s: &Rc<Session>) {
        let film = s.film.is_active();
        let window = &s.modes[2].1;
        // a film of one window: GNOME cannot either
        window.set_sensitive(!film);
        if film && window.is_active() {
            // comes back here
            s.modes[0].1.set_active(true);
            return;
        }
        let mode = s.mode();
        self.mode.set(mode);
        self.show_pointer.set(s.pointer.is_active());
        s.pointer.set_sensitive(mode != Mode::Window);
        self.sound.set(s.sound());
        s.computer.set_visible(film);
        s.microphone.set_visible(film);
        // seen without a second look: who listens
        let Sound { computer, microphone } = s.sound();
        s.computer.set_icon_name(if computer { "audio-volume-high-symbolic" } else { "audio-volume-muted-symbolic" });
        s.microphone.set_icon_name(if microphone { "audio-input-microphone-symbolic" } else { "microphone-disabled-symbolic" });
        if film {
            s.take.add_css_class("film");
        } else {
            s.take.remove_css_class("film");
        }
        // ---- drawing: on pictures only
        let draws = s.draw.is_active() && !film;
        s.draw.set_visible(!film);
        s.bar.set_visible(draws);
        self.tool.set(s.tools.iter().find(|t| t.1.is_active()).map_or(Tool::default(), |t| t.0));
        self.color.set(s.colors.iter().position(|c| c.is_active()).unwrap_or(0));
        s.pen.on.set(draws);
        s.pen.tool.set(self.tool.get());
        s.pen.color.set(self.color.get());
        // a bar is black, a block has the colour of what it covers
        s.colors.iter().for_each(|c| c.set_sensitive(!matches!(self.tool.get(), Tool::Bar | Tool::Blocks)));
        s.take.set_tooltip_text(Some(if film { "Record (Enter)" } else { "Take a Screenshot (Enter)" }));
        for (_, st) in &s.layers {
            st.imp().mode.set(mode);
            st.imp().no_marks.set(film);
            st.imp().show_pointer.set(s.pointer.is_active() && mode != Mode::Window);
            st.queue_draw();
        }
        if mode == Mode::Window && !s.thumbs.replace(true) {
            let s = s.clone();
            glib::spawn_future_local(async move {
                let all = windows(&s.shots).await;
                let last = all.first().map(|w| w.0.id);
                for ((_, st), shot) in s.layers.iter().zip(&s.shots) {
                    let here = all.iter().filter(|w| w.0.output == shot.name);
                    st.set_thumbs(here.map(|(w, t)| Thumb { id: w.id, title: w.title.clone(), texture: t.clone(), at: Area::default() }).collect());
                    st.imp().window.set(last.filter(|id| st.imp().thumbs.borrow().iter().any(|t| t.id == *id)));
                }
            });
        }
    }

    fn key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let Some(s) = self.session.borrow().clone() else { return false };
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let choose = |m: Mode| {
            let b = &s.modes.iter().find(|x| x.0 == m).expect("all are there").1;
            if b.is_sensitive() {
                b.set_active(true);
            }
        };
        use gdk::Key as K;
        match key.to_lower() {
            // first the pen is put away
            K::Escape if s.pen.on.get() => s.draw.set_active(false),
            K::Escape => self.dismiss(),
            K::z if ctrl => s.undo(),
            K::d if !s.film.is_active() => s.draw.set_active(!s.draw.is_active()),
            K::_1 | K::_2 | K::_3 | K::_4 | K::_5 | K::_6 | K::_7 if s.pen.on.get() => {
                let n = key.to_unicode().and_then(|c| c.to_digit(10)).unwrap_or(1) as usize;
                s.tools[n - 1].1.set_active(true);
            }
            K::Return | K::KP_Enter | K::space => self.take(),
            // a picture goes to the clipboard anyway
            K::c if ctrl => self.take(),
            K::s => choose(Mode::Area),
            K::c => choose(Mode::Screen),
            K::w => choose(Mode::Window),
            K::v => if s.film.is_active() { &s.photo } else { &s.film }.set_active(true),
            K::p => s.pointer.set_active(!s.pointer.is_active()),
            K::a if s.film.is_active() => s.computer.set_active(!s.computer.is_active()),
            K::m if s.film.is_active() => s.microphone.set_active(!s.microphone.is_active()),
            _ => return false,
        }
        true
    }

    fn dismiss(&self) {
        if let Some(s) = self.session.take() {
            self.keep(&s);
            s.close();
        }
    }

    /// Remembers the area.
    fn keep(&self, s: &Session) {
        if let Some((shot, a)) = s.shots.iter().zip(&s.layers).find_map(|(shot, l)| Some((shot, l.1.imp().area.get()?))) {
            self.area.replace(Some((shot.name.clone(), a)));
        }
    }

    fn take(&self) {
        let Some(s) = self.session.borrow().clone() else { return };
        let film = s.film.is_active();
        let found = s.shots.iter().zip(&s.layers).find_map(|(shot, (_, st))| {
            let i = st.imp();
            let whole = Area { x: 0.0, y: 0.0, ..shot.place };
            match s.mode() {
                Mode::Area => i.area.get().map(|a| (shot, st, a, None)),
                Mode::Screen => i.chosen.get().then_some((shot, st, whole, None)),
                Mode::Window => {
                    let id = i.window.get()?;
                    let t = i.thumbs.borrow().iter().find(|t| t.id == id)?.clone();
                    Some((shot, st, t.at, Some((t.texture, st.marks(Some(id))))))
                }
            }
        });
        // no window is chosen: the question stays
        let Some((shot, stage, area, window)) = found else { return };
        if film {
            let what = What { monitor: shot.name.clone(), region: (s.mode() == Mode::Area).then(|| area.region()), pointer: s.pointer.is_active(), sound: s.sound() };
            self.dismiss();
            self.record(what);
            return;
        }
        let Some(whole) = stage.picture() else { return };
        let marks = stage.marks(None);
        let (name, screen) = (shot.name.clone(), (shot.place.w, shot.place.h));
        let mode = s.mode();
        self.dismiss();
        self.flash(&name, area);
        // never without the marks: something may be under them
        self.save(move || {
            let marked = |t: gdk::Texture, marks: &[Mark], scale: f64| if marks.is_empty() { Some(t) } else { markup::apply(&t, marks, scale) };
            if let Some((t, marks)) = window {
                return marked(t, &marks, 1.0);
            }
            let scale = whole.width() as f64 / screen.0;
            let whole = marked(whole, &marks, scale)?;
            Some(match mode {
                Mode::Screen => whole,
                _ => cut(&whole, area, screen),
            })
        });
    }

    fn record(&self, what: What) {
        let dir = folder(glib::UserDirectory::Videos, "Videos", "Screencasts");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return self.failed("No Recording", &format!("{}: {e}", dir.display()));
        }
        let base = name(&dir, "Screencast", &now());
        let me = self.me.clone();
        let recorder = self.recorder.clone();
        // the question has to be off the screen first
        glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
            recorder.start(what, base, move |r| {
                let Some(me) = me.upgrade() else { return };
                match r {
                    Ok(Film { path, silent }) => {
                        let mut body = String::from("Click here to view the video.");
                        if !silent.is_empty() {
                            body += &format!(" There was no sound from {}.", silent.join(" and "));
                        }
                        me.say("Screencast Recorded", &body, Some((&path, false)));
                    }
                    Err(e) => me.failed("The Recording Failed", &e),
                }
            });
        });
    }

    /// Shift+Print: all monitors, without a question.
    pub fn everything(&self) {
        if self.session.borrow().is_some() || self.busy.replace(true) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        glib::spawn_future_local(async move {
            let shots = shoot(&(me.monitors)(), false).await;
            me.busy.set(false);
            match shots {
                Ok(shots) => {
                    for s in &shots {
                        me.flash(&s.name, Area { x: 0.0, y: 0.0, ..s.place });
                    }
                    me.save(move || together(&shots));
                }
                Err(e) => me.failed("No Screenshot", &e),
            }
        });
    }

    /// Alt+Print: the window in use.
    pub fn window(&self) {
        if self.session.borrow().is_some() || self.busy.replace(true) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        glib::spawn_future_local(async move {
            // for where it is, and when the plugin is missing
            let shots = shoot(&(me.monitors)(), false).await.unwrap_or_default();
            let found = {
                let sizes: Vec<(String, (f64, f64))> = shots.iter().map(|s| (s.name.clone(), (s.place.w, s.place.h))).collect();
                gio::spawn_blocking(move || {
                    let focused = wayfire::call("window-rules/get-focused-view", json!({}))?["info"]["id"].as_u64()?;
                    let views = wayfire::call("window-rules/list-views", json!({}))?;
                    let w = in_sight(&views, |n| sizes.iter().find(|s| s.0 == n).map(|s| s.1)).into_iter().find(|w| w.id == focused)?;
                    let t = portrait(w.id).or_else(|| from_shot(&w, &shots))?;
                    Some((w, t))
                })
                .await
            };
            me.busy.set(false);
            match found {
                Ok(Some((w, t))) => {
                    me.flash(&w.output, w.area);
                    me.save(move || Some(t));
                }
                _ => me.failed("No Screenshot", "No window is in use."),
            }
        });
    }

    /// Writes the picture, puts it on the clipboard, and says so.
    fn save(&self, picture: impl FnOnce() -> Option<gdk::Texture> + Send + 'static) {
        let dir = folder(glib::UserDirectory::Pictures, "Pictures", "Screenshots");
        let when = now();
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(move || -> Result<PathBuf, String> {
                let png = picture().ok_or("the picture is empty")?.save_to_png_bytes();
                capture::copy_png(png.to_vec());
                let fail = |e: std::io::Error| format!("{}: {e}. It is on the clipboard.", dir.display());
                std::fs::create_dir_all(&dir).map_err(fail)?;
                let path = name(&dir, "Screenshot", &when).with_extension_added("png");
                std::fs::write(&path, &png).map_err(fail)?;
                Ok(path)
            })
            .await
            .unwrap_or_else(|_| Err("the screenshot broke off".into()));
            let Some(me) = me.upgrade() else { return };
            match r {
                Ok(p) => me.say("Screenshot Captured", "You can paste the image from the clipboard.", Some((&p, true))),
                Err(e) => me.failed("The Screenshot Is Not Saved", &e),
            }
        });
    }

    /// What was taken lights up for a moment.
    fn flash(&self, monitor: &str, area: Area) {
        let Some(m) = (self.monitors)().into_iter().find(|m| m.connector().as_deref() == Some(monitor)) else { return };
        let window = layer(&self.app, &m, "splash-flash");
        window.set_keyboard_mode(KeyboardMode::None);
        window.connect_realize(|w| {
            if let Some(s) = w.surface() {
                s.set_input_region(&gtk::cairo::Region::create());
            }
        });
        let (x, y, w, h) = area.region();
        let light = gtk::Box::builder().css_classes(["capture-flash"]).halign(gtk::Align::Start).valign(gtk::Align::Start).margin_start(x.max(0)).margin_top(y.max(0)).width_request(w).height_request(h).build();
        // larger than the monitor is no reason to grow
        let clip = gtk::ScrolledWindow::builder().child(&light).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::External).build();
        window.set_child(Some(&clip));
        window.present();
        let target = adw::CallbackAnimationTarget::new(move |v| light.set_opacity(v));
        let a = adw::TimedAnimation::new(&window, 0.7, 0.0, 400, target);
        a.set_easing(adw::Easing::EaseOutQuad);
        a.connect_done(move |_| window.destroy());
        a.play();
    }
}

trait Added {
    fn with_extension_added(self, ending: &str) -> PathBuf;
}

impl Added for PathBuf {
    /// The name has no ending yet, but may have a dot.
    fn with_extension_added(self, ending: &str) -> PathBuf {
        let mut s = self.into_os_string();
        s.push(".");
        s.push(ending);
        s.into()
    }
}

/// A window over all of `monitor`, the top bar included.
fn layer(app: &adw::Application, monitor: &gdk::Monitor, name: &str) -> gtk::ApplicationWindow {
    let window = gtk::ApplicationWindow::new(app);
    window.add_css_class("capture-window");
    window.init_layer_shell();
    window.set_namespace(Some(name));
    window.set_layer(Layer::Overlay);
    window.set_monitor(Some(monitor));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_exclusive_zone(-1);
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Area = Area { x: 100.0, y: 100.0, w: 200.0, h: 100.0 };
    const SCREEN: (f64, f64) = (800.0, 600.0);

    fn sides(left: bool, right: bool, top: bool, bottom: bool) -> Hold {
        Hold::Sides { left, right, top, bottom }
    }

    #[test]
    fn holding() {
        assert_eq!(A.hold(200.0, 150.0), Hold::Whole);
        assert_eq!(A.hold(50.0, 150.0), Hold::New);
        assert_eq!(A.hold(95.0, 95.0), sides(true, false, true, false));
        assert_eq!(A.hold(305.0, 150.0), sides(false, true, false, false));
        // the middle of a small one moves it
        let small = Area { w: 20.0, h: 20.0, ..A };
        assert_eq!(small.hold(110.0, 110.0), Hold::Whole);
    }

    #[test]
    fn dragging() {
        let d = |hold, from, to| A.dragged(hold, from, to, SCREEN);
        assert_eq!(d(Hold::Whole, (0.0, 0.0), (10.0, -10.0)), Area { x: 110.0, y: 90.0, ..A });
        // not off the screen
        assert_eq!(d(Hold::Whole, (0.0, 0.0), (900.0, 900.0)), Area { x: 600.0, y: 500.0, ..A });
        assert_eq!(d(sides(false, true, false, false), (300.0, 150.0), (350.0, 400.0)), Area { w: 250.0, ..A });
        // over the other side: it turns around
        assert_eq!(d(sides(true, false, false, false), (100.0, 150.0), (350.0, 150.0)), Area { x: 300.0, w: 50.0, ..A });
        assert_eq!(d(Hold::New, (50.0, 60.0), (10.0, 1000.0)), Area { x: 10.0, y: 60.0, w: 40.0, h: 540.0 });
        assert_eq!(Area { x: 1.5, y: 2.0, w: 2.0, h: 3.2 }.region(), (1, 2, 3, 4));
    }

    #[test]
    fn rows_of_windows() {
        let bounds = Area { x: 0.0, y: 0.0, w: 1000.0, h: 500.0 };
        // one stays as large as it is, in the middle
        assert_eq!(arrange(&[(200.0, 100.0)], bounds, 40.0), [Area { x: 400.0, y: 200.0, w: 200.0, h: 100.0 }]);
        assert!(arrange(&[], bounds, 40.0).is_empty());
        for n in 2..12 {
            let places = arrange(&vec![(1600.0, 900.0); n], bounds, 40.0);
            assert_eq!(places.len(), n);
            for (i, a) in places.iter().enumerate() {
                assert!(a.x > -0.01 && a.y > -0.01 && a.x + a.w < 1000.01 && a.y + a.h < 500.01, "{a:?}");
                assert!(places[..i].iter().all(|b| !(a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h)));
            }
        }
    }

    #[test]
    fn cutting() {
        // 4 x 2 pixels on a monitor of 2 x 1: scaled twice
        let t = pixels(4, 2, glib::Bytes::from_owned((0..8u8).flat_map(|n| [n, n, n, 255]).collect::<Vec<_>>()));
        let c = cut(&t, Area { x: 1.0, y: 0.0, w: 1.0, h: 1.0 }, (2.0, 1.0));
        let mut data = vec![0; 16];
        c.download(&mut data, 8);
        assert_eq!((c.width(), c.height()), (2, 2));
        assert_eq!(data.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [2, 3, 6, 7]);
    }

    #[test]
    fn two_monitors() {
        let shot = |x: f64, w: usize, scale: f64, n: u8| Shot {
            name: String::new(),
            place: Area { x, y: 0.0, w: w as f64 / scale, h: 2.0 / scale },
            plain: pixels(w, 2, glib::Bytes::from_owned([n, n, n, 255].repeat(w * 2))),
            pointer: None,
        };
        let t = together(&[shot(-4.0, 4, 1.0, 50), shot(0.0, 4, 1.0, 90)]).unwrap();
        assert_eq!((t.width(), t.height()), (8, 2));
        let mut data = vec![0; 64];
        t.download(&mut data, 32);
        assert_eq!((data[0], data[28]), (50, 90));
        // one of them is twice as sharp
        assert_eq!(together(&[shot(0.0, 4, 1.0, 1), shot(4.0, 4, 2.0, 1)]).unwrap().width(), 12);
    }

    #[test]
    fn which_windows() {
        let v = |id: u64, x: f64, used: i64, more: Value| {
            let mut v = json!({"id": id, "role": "toplevel", "mapped": true, "minimized": false, "title": "T", "output-name": "A", "last-focus-timestamp": used, "geometry": {"x": x, "y": 0, "width": 100, "height": 100}});
            for (k, n) in more.as_object().unwrap() {
                v[k] = n.clone();
            }
            v
        };
        let all = json!([v(1, 0.0, 5, json!({})), v(2, 10.0, 9, json!({})), v(3, 800.0, 10, json!({})), v(4, 0.0, 11, json!({"minimized": true})), v(5, 0.0, 12, json!({"role": "desktop-environment"})), v(6, 0.0, 13, json!({"output-name": "gone"}))]);
        let seen = in_sight(&all, |n| (n == "A").then_some(SCREEN));
        assert_eq!(seen.iter().map(|w| w.id).collect::<Vec<_>>(), [2, 1]);
        assert!(in_sight(&Value::Null, |_| None).is_empty());
    }

    #[test]
    fn names() {
        let dir = std::env::temp_dir().join(format!("splash-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = name(&dir, "Screenshot", "2026-12-23 18-40-12");
        assert_eq!(first, dir.join("Screenshot From 2026-12-23 18-40-12"));
        std::fs::write(first.with_extension_added("png"), "").unwrap();
        assert_eq!(name(&dir, "Screenshot", "2026-12-23 18-40-12"), dir.join("Screenshot From 2026-12-23 18-40-12-1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
