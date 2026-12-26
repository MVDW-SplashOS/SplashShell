//! The scripts that draw live app icons and desktop widgets.
//!
//! An app ships a folder `share/splashos/live/<desktop id>/` with a
//! `main.rhai`; that it is there is enough (Flatpak drops keys it does not
//! know from desktop files, so nothing can be asked there). It is a Rhai
//! script with a function for every place it draws on, `icon(c, ctx)` and
//! `widget(c, ctx)`, that paints one frame, and constants for its settings.
//! liveicon.rs decides when; the developer manual (repository `manual`,
//! developer-manual/adaptive-icons.md) has the whole reference: change it
//! together with this file.
//!
//! What the app knows comes from `data.json` in the same folder of the
//! app's own data (`ctx.data`): it does not have to run to be drawn.
//!
//! To add something without breaking the scripts there are: a new field in
//! `ctx`, a new function on the canvas, a new constant, or a new
//! function for a new place. Anything else needs a new API number.
//!
//! The scripts come from any app and run inside the shell, so they get
//! nothing but the canvas, the time, their own data (and pictures, see
//! pictures.rs) and what the user lets them know (sources.rs): no files, no
//! modules, no sleeping, and a limit on everything that takes time or
//! memory. Nothing is kept from one frame to the next.

use crate::pictures::{self, stamp, Pictures, Stamp};
use crate::renderer::{self, Renderer, Request};
use crate::{liveicon, sources};
use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib, gsk, pango};
use rhai::{Dynamic, Engine, EvalAltResult, Map, Scope, AST};
use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// What `const API` may ask for.
const API: i64 = 1;
/// Of a script, and of an app's data.
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Per frame.
const MAX_OPERATIONS: u64 = 20_000;
const MAX_DRAWINGS: u32 = 300;
const MAX_SAVES: usize = 16;
const MAX_STRING: usize = 4096;
const MAX_TEXT: usize = 32;
const MAX_LABEL: usize = 256;
const MAX_FPS: i64 = 30;

type Res<T = ()> = Result<T, Box<EvalAltResult>>;

/// A place to draw on. Its size is in the units of the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub name: &'static str,
    /// of a widget: small, medium or large
    pub size: &'static str,
    pub width: i32,
    pub height: i32,
}

pub const ICON: Surface = Surface { name: "icon", size: "", width: 128, height: 128 };

pub struct Script {
    ast: AST,
    /// Frames a second, from `const FPS`.
    pub fps: u32,
    /// The picture to draw the icon on, from `const FACE`.
    pub face: Option<String>,
    /// What of the system it wants to know, from `const NEEDS`.
    pub needs: Vec<String>,
    /// Who draws its frames, from `const RENDERER`.
    pub renderer: Option<String>,
    /// Is there an `fps(ctx)`, for a rate that is not always the same?
    has_rate: bool,
    /// Is there an `icon`?
    draws_icon: bool,
    /// From `const WIDGET_SIZES`; none without a `widget`.
    widget_sizes: Vec<String>,
}

/// One frame to draw.
pub struct Frame<'a> {
    pub surface: Surface,
    /// Of the canvas to the widget, and of that to the pixels of the screen.
    pub scale: f64,
    pub pixels: f64,
    pub t: f64,
    pub now: &'a glib::DateTime,
    pub data: Dynamic,
    pub known: Vec<(String, serde_json::Value)>,
    pub pictures: Option<Rc<Pictures>>,
    pub renderer: Option<Rc<Renderer>>,
}

/// A part of a widget that does something.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub name: String,
    pub target: Option<String>,
    /// left, top, right, bottom, in the units of the canvas
    area: [f64; 4],
}

impl Action {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let [left, top, right, bottom] = self.area;
        (left..right).contains(&x) && (top..bottom).contains(&y)
    }
}

/// The script of `app`, if it has one.
pub fn find(app: &gio::DesktopAppInfo) -> Option<Source> {
    let id = app.id()?;
    let id = id.strip_suffix(".desktop").unwrap_or(&id);
    let desktop = app.filename();
    let flatpak = app.string("X-Flatpak");
    let flatpak = flatpak.as_deref().filter(|a| !a.contains('/') && !a.starts_with('.'));
    let user = glib::user_data_dir();
    let script = scripts(id, desktop.as_deref(), flatpak, &user, &glib::system_data_dirs()).into_iter().find(|p| p.is_file())?;
    Some(Source::new(id, flatpak.unwrap_or(id), script, data(id, flatpak, &user, &glib::home_dir())))
}

/// The folder of an app in a `share`.
fn folder(share: &Path, id: &str) -> PathBuf {
    share.join("splashos/live").join(id)
}

/// Where a script can be, best first. The user's own comes before the
/// installed one, to try things out.
fn scripts(id: &str, desktop: Option<&Path>, flatpak: Option<&str>, user: &Path, system: &[PathBuf]) -> Vec<PathBuf> {
    let mut shares = vec![user.to_path_buf()];
    // Flatpak exports the desktop file and the icons of an app, but not its
    // other files: those are next to the exports
    if let (Some(desktop), Some(app)) = (desktop, flatpak) {
        if let Some(root) = desktop.ancestors().find(|d| d.ends_with("exports/share")).and_then(|e| e.ancestors().nth(2)) {
            shares.push(root.join("app").join(app).join("current/active/files/share"));
        }
    }
    shares.extend_from_slice(system);
    shares.iter().map(|s| folder(s, id).join("main.rhai")).collect()
}

/// Where an app writes its data: below the XDG_DATA_HOME it sees itself.
fn data(id: &str, flatpak: Option<&str>, user: &Path, home: &Path) -> PathBuf {
    let share = match flatpak {
        Some(app) => home.join(".var/app").join(app).join("data"),
        None => user.to_path_buf(),
    };
    folder(&share, id).join("data.json")
}

fn read(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("larger than {} KiB", MAX_FILE_BYTES / 1024));
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

fn read_data(path: &Path) -> Result<Dynamic, String> {
    serde_json::from_str(&read(path)?).map(dynamic).map_err(|e| e.to_string())
}

fn dynamic(v: serde_json::Value) -> Dynamic {
    use serde_json::Value;
    match v {
        Value::Null => Dynamic::UNIT,
        Value::Bool(b) => b.into(),
        Value::Number(n) => n.as_i64().map(Dynamic::from).or(n.as_f64().map(Dynamic::from)).unwrap_or_default(),
        Value::String(s) => s.into(),
        Value::Array(a) => a.into_iter().map(dynamic).collect::<Vec<_>>().into(),
        Value::Object(o) => o.into_iter().map(|(k, v)| (k.into(), dynamic(v))).collect::<Map>().into(),
    }
}

impl Script {
    pub fn parse(source: &str) -> Result<Script, String> {
        let ast = ENGINE.with(|e| e.compile(source)).map_err(|e| e.to_string())?;
        let constant = |name: &str| ast.iter_literal_variables(true, false).find(|(n, ..)| *n == name).map(|(_, _, v)| v);
        let whole = |name: &str| constant(name).map(|v| v.as_int().map_err(|_| format!("{name} is not a whole number"))).transpose();
        let api = whole("API")?.ok_or("no const API: this shell has API 1")?;
        if !(1..=API).contains(&api) {
            return Err(format!("this is for API {api}, the shell has {API}"));
        }
        let fps = whole("FPS")?.unwrap_or(1).clamp(1, MAX_FPS) as u32;
        let face = constant("FACE").map(|v| v.into_string().map_err(|_| "FACE is not a text".to_string())).transpose()?;
        let renderer = constant("RENDERER").map(|v| v.into_string().map_err(|_| "RENDERER is not a text".to_string())).transpose()?;
        let list = |name: &str| {
            let texts = |v: Dynamic| v.into_array().ok()?.into_iter().map(|v| v.into_string().ok()).collect::<Option<Vec<_>>>();
            constant(name).map(|v| texts(v).ok_or(format!("{name} is not a list of texts"))).transpose()
        };
        let needs = list("NEEDS")?.unwrap_or_default();
        let has = |name: &str| ast.iter_functions().any(|f| f.name == name && f.params.len() == 2);
        let (draws_icon, draws_widget) = (has("icon"), has("widget"));
        let has_rate = ast.iter_functions().any(|f| f.name == "fps" && f.params.len() == 1);
        let widget_sizes = match (draws_widget, list("WIDGET_SIZES")?) {
            (true, sizes) => sizes.unwrap_or_else(|| vec!["small".into()]),
            (false, Some(_)) => return Err("WIDGET_SIZES, but no function widget(c, ctx)".into()),
            (false, None) => Vec::new(),
        };
        if !draws_icon && !draws_widget {
            return Err("no function icon(c, ctx) or widget(c, ctx)".into());
        }
        Ok(Script { ast, fps, face, needs, renderer, has_rate, draws_icon, widget_sizes })
    }

    pub fn draws(&self, surface: &Surface) -> bool {
        if surface.size.is_empty() { self.draws_icon } else { self.widget_sizes.iter().any(|s| s == surface.size) }
    }

    /// Frames a second with this data: what `fps(ctx)` says, else `const FPS`.
    /// Where animations are off (`animate`) that constant does not count, but
    /// the function does: it answers what the user chose for this app, such as
    /// a second hand that glides.
    pub fn rate(&self, surface: &Surface, data: Dynamic, animate: bool) -> Result<u32, String> {
        if !self.has_rate {
            return Ok(if animate { self.fps } else { 1 });
        }
        let mut ctx = place(surface);
        ctx.insert("data".into(), data);
        let fps = ENGINE.with(|e| e.call_fn::<Dynamic>(&mut Scope::new(), &self.ast, "fps", (ctx,))).map_err(|e| e.to_string())?;
        fps.as_int().map(|n| n.clamp(1, MAX_FPS) as u32).map_err(|kind| format!("fps(ctx) gives {kind}, not a whole number"))
    }

    /// Paint a frame. Gives what can be pressed in it.
    pub fn draw(&self, cr: &cairo::Context, f: Frame) -> Result<Vec<Action>, String> {
        let _ = cr.save();
        cr.scale(f.scale, f.scale);
        let Ok(back) = cr.matrix().try_invert() else { return Ok(Vec::new()) };
        let system: Map = f.known.into_iter().map(|(k, v)| (k.into(), dynamic(v))).collect();
        let mut ctx = place(&f.surface);
        ctx.extend([("t", f.t.into()), ("now", Dynamic::from(Now(f.now.clone()))), ("data", f.data), ("system", system.into())].map(|(k, v): (&str, Dynamic)| (k.into(), v)));
        let view = View {
            surface: f.surface,
            pixels: f.scale * f.pixels,
            t: f.t,
            back,
            pictures: f.pictures,
            renderer: f.renderer,
            renders: self.renderer.is_some(),
            actions: RefCell::default(),
        };
        let canvas = Canvas { cr: cr.clone(), drawings: Rc::default(), saves: Rc::default(), view: Rc::new(view) };
        canvas.cr.set_source_rgb(0.0, 0.0, 0.0);
        let function = if f.surface.size.is_empty() { "icon" } else { "widget" };
        let args = (canvas.clone(), ctx);
        let result = ENGINE.with(|e| e.call_fn::<Dynamic>(&mut Scope::new(), &self.ast, function, args));
        // what the script saved and did not restore, and our own
        for _ in 0..=canvas.saves.get() {
            let _ = cr.restore();
        }
        cr.new_path();
        result.map(|_| canvas.view.actions.take()).map_err(|e| e.to_string())
    }
}

/// What `ctx` always has: where it draws.
fn place(s: &Surface) -> Map {
    let fields: [(&str, Dynamic); 4] = [("surface", s.name.into()), ("size", s.size.into()), ("width", (s.width as i64).into()), ("height", (s.height as i64).into())];
    fields.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

/// What a script draws on.
#[derive(Clone)]
struct Canvas {
    cr: cairo::Context,
    drawings: Rc<Cell<u32>>,
    saves: Rc<Cell<usize>>,
    view: Rc<View>,
}

/// What a canvas belongs to.
struct View {
    surface: Surface,
    /// of the screen, for one unit of the canvas
    pixels: f64,
    t: f64,
    /// from where cairo draws to the units of the canvas
    back: cairo::Matrix,
    pictures: Option<Rc<Pictures>>,
    renderer: Option<Rc<Renderer>>,
    /// Does the script have a RENDERER? (It may not be there, in a test.)
    renders: bool,
    actions: RefCell<Vec<Action>>,
}

/// The local date and time.
#[derive(Clone)]
struct Now(glib::DateTime);

fn fail<T>(message: impl Into<String>) -> Res<T> {
    Err(message.into().into())
}

/// A number, whole or not. Cairo takes no nonsense: one bad number would
/// stop all that follows.
fn num(v: &Dynamic) -> Res<f64> {
    match v.as_float().or_else(|_| v.as_int().map(|i| i as f64)) {
        Ok(n) if n.is_finite() && n.abs() <= 100_000.0 => Ok(n),
        Ok(n) => fail(format!("{n} is not a usable number")),
        Err(kind) => fail(format!("a number is needed here, not {kind}")),
    }
}

fn nums<const N: usize>(v: [&Dynamic; N]) -> Res<[f64; N]> {
    let mut out = [0.0; N];
    for (o, v) in out.iter_mut().zip(v) {
        *o = num(v)?;
    }
    Ok(out)
}

fn rgba(color: &str) -> Res<gdk::RGBA> {
    gdk::RGBA::parse(color).or_else(|_| fail(format!("\"{color}\" is not a colour")))
}

fn path(data: &str) -> Res<gsk::Path> {
    gsk::Path::parse(data).or_else(|_| fail("this is not an SVG path"))
}

/// Degrees clockwise from twelve, as cairo wants them.
fn angle(degrees: f64) -> f64 {
    (degrees - 90.0) / 360.0 * TAU
}

impl Canvas {
    fn count(&self) -> Res {
        self.drawings.set(self.drawings.get() + 1);
        if self.drawings.get() > MAX_DRAWINGS {
            return fail(format!("more than {MAX_DRAWINGS} drawings in a frame"));
        }
        Ok(())
    }

    fn fill(&self) -> Res {
        self.count()?;
        let _ = self.cr.fill();
        Ok(())
    }

    fn stroke(&self, width: f64) -> Res {
        self.count()?;
        self.cr.set_line_cap(cairo::LineCap::Round);
        self.cr.set_line_join(cairo::LineJoin::Round);
        self.cr.set_line_width(width.max(0.0));
        let _ = self.cr.stroke();
        Ok(())
    }

    fn circle(&self, x: f64, y: f64, r: f64) {
        self.cr.new_path();
        self.cr.arc(x, y, r.max(0.0), 0.0, TAU);
    }

    fn rect(&self, [x, y, w, h, r]: [f64; 5]) {
        let (w, h) = (w.max(0.0), h.max(0.0));
        let r = r.clamp(0.0, w.min(h) / 2.0);
        let cr = &self.cr;
        cr.new_path();
        for (cx, cy, from) in [(x + w - r, y + r, 0.0), (x + w - r, y + h - r, 90.0), (x + r, y + h - r, 180.0), (x + r, y + r, 270.0)] {
            cr.arc(cx, cy, r, angle(from), angle(from + 90.0));
        }
        cr.close_path();
    }

    fn transform(&self, f: impl Fn(&cairo::Context)) -> Res {
        f(&self.cr);
        let m = self.cr.matrix();
        if (m.xx() * m.yy() - m.xy() * m.yx()).abs() < 1e-9 || [m.x0(), m.y0(), m.xx(), m.yy()].iter().any(|v| v.abs() > 1e6) {
            return fail("scaled or moved too far");
        }
        Ok(())
    }

    fn scale(&self, x: f64, y: f64) -> Res {
        // nothing is a fine size to grow from, but not for cairo
        let some = |v: f64| if v.abs() < 0.001 { 0.001 } else { v };
        self.transform(|cr| cr.scale(some(x), some(y)))
    }

    fn text(&self, text: &str, at: [f64; 3], font: &str) -> Res {
        self.count()?;
        if text.chars().count() > MAX_TEXT {
            return fail(format!("text longer than {MAX_TEXT} characters"));
        }
        let [x, y, size] = at;
        text_size(size)?;
        self.cr.new_path();
        let most = if self.view.surface == ICON { 100.0 } else { self.view.surface.width as f64 - 24.0 };
        liveicon::centred(&self.cr, text, font, size, (x, y), most);
        Ok(())
    }

    /// One line from `x`, cut off at `width`, around the height `y`.
    fn label(&self, text: &str, [x, y, width, size]: [f64; 4], font: &str) -> Res {
        self.count()?;
        if text.chars().count() > MAX_LABEL {
            return fail(format!("a label longer than {MAX_LABEL} characters"));
        }
        text_size(size)?;
        let layout = pangocairo::functions::create_layout(&self.cr);
        let mut font = pango::FontDescription::from_string(font);
        font.set_absolute_size(size * pango::SCALE as f64);
        layout.set_font_description(Some(&font));
        layout.set_single_paragraph_mode(true);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_width((width.clamp(1.0, 4096.0) * pango::SCALE as f64) as i32);
        layout.set_text(text);
        self.cr.new_path();
        self.cr.move_to(x, y - layout.size().1 as f64 / pango::SCALE as f64 / 2.0);
        pangocairo::functions::show_layout(&self.cr, &layout);
        self.cr.new_path();
        Ok(())
    }

    /// `picture` fills the rectangle; what does not fit is cut off.
    fn picture(&self, picture: &cairo::ImageSurface, at: [f64; 5]) {
        let [x, y, w, h, _] = at;
        let (iw, ih) = (picture.width() as f64, picture.height() as f64);
        let scale = (w / iw).max(h / ih);
        if scale <= 0.0 || !scale.is_finite() {
            return;
        }
        let cr = &self.cr;
        let _ = cr.save();
        self.rect(at);
        cr.clip();
        cr.translate(x + (w - iw * scale) / 2.0, y + (h - ih * scale) / 2.0);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(picture, 0.0, 0.0);
        let _ = cr.paint();
        let _ = cr.restore();
    }

    fn image(&self, name: &str, at: [f64; 5]) -> Res<bool> {
        self.count()?;
        let Some(pictures) = &self.view.pictures else { return Ok(false) };
        let picture = pictures.get(name).or_else(fail)?;
        if let Some(picture) = &picture {
            self.picture(picture, at);
        }
        Ok(picture.is_some())
    }

    fn frame(&self, at: [f64; 5]) -> Res<bool> {
        self.count()?;
        if !self.view.renders {
            return fail("a frame needs a const RENDERER");
        }
        let Some(renderer) = &self.view.renderer else { return Ok(false) };
        let pixels = |v: f64| (v * self.view.pixels).ceil().clamp(1.0, 1e4) as i32;
        let View { surface: Surface { name: surface, size, .. }, t: time, .. } = *self.view;
        let frame = renderer.frame(Request { surface, size, width: pixels(at[2]), height: pixels(at[3]), time });
        if let Some(frame) = &frame {
            self.picture(frame, at);
        }
        Ok(frame.is_some())
    }

    fn action(&self, name: &str, target: Option<&str>, [x, y, w, h]: [f64; 4]) -> Res {
        self.count()?;
        // for cairo's matrix of now, in the units we started with
        let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)].map(|(x, y)| {
            let (x, y) = self.cr.user_to_device(x, y);
            self.view.back.transform_point(x, y)
        });
        let area = corners.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |[l, t, r, b], (x, y)| [l.min(*x), t.min(*y), r.max(*x), b.max(*y)]);
        self.view.actions.borrow_mut().push(Action { name: name.into(), target: target.map(Into::into), area });
        Ok(())
    }
}

fn text_size(size: f64) -> Res {
    if (0.0..=256.0).contains(&size) { Ok(()) } else { fail("a text size is from 0 to 256") }
}

thread_local! {
    static ENGINE: Engine = engine();
    /// `--preview` shows what a script prints, the shell does not.
    static PRINT: Cell<bool> = const { Cell::new(false) };
}

fn engine() -> Engine {
    let mut e = Engine::new();
    e.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    e.disable_symbol("eval").disable_symbol("import");
    e.set_max_operations(MAX_OPERATIONS);
    e.set_max_call_levels(16);
    e.set_max_expr_depths(64, 64);
    e.set_max_string_size(MAX_STRING);
    e.set_max_array_size(512);
    e.set_max_map_size(128);
    // these stop the whole shell, not the script
    e.register_fn("sleep", |_: i64| fail::<()>("there is no sleep in an icon: use ctx.t"));
    e.register_fn("sleep", |_: f64| fail::<()>("there is no sleep in an icon: use ctx.t"));
    let print = |text: &str| {
        if PRINT.get() {
            eprintln!("{text}");
        }
    };
    e.on_print(print);
    e.on_debug(move |text, _, pos| print(&format!("{pos:?}: {text}")));

    canvas(&mut e);
    time(&mut e);
    helpers(&mut e);
    e
}

fn canvas(e: &mut Engine) {
    type D = Dynamic;
    type C<'a> = &'a mut Canvas;
    e.register_type_with_name::<Canvas>("Canvas");

    e.register_fn("color", |c: C, color: &str| -> Res {
        c.cr.set_source_color(&rgba(color)?);
        Ok(())
    });
    e.register_fn("color", |c: C, color: &str, alpha: D| -> Res {
        let color = rgba(color)?;
        c.cr.set_source_color(&color.with_alpha(color.alpha() * num(&alpha)?.clamp(0.0, 1.0) as f32));
        Ok(())
    });
    e.register_fn("gradient", |c: C, x1: D, y1: D, x2: D, y2: D, from: &str, to: &str| -> Res {
        let [x1, y1, x2, y2] = nums([&x1, &y1, &x2, &y2])?;
        let g = cairo::LinearGradient::new(x1, y1, x2, y2);
        for (at, color) in [(0.0, rgba(from)?), (1.0, rgba(to)?)] {
            g.add_color_stop_rgba(at, color.red() as f64, color.green() as f64, color.blue() as f64, color.alpha() as f64);
        }
        let _ = c.cr.set_source(&g);
        Ok(())
    });

    e.register_fn("fill_circle", |c: C, x: D, y: D, r: D| -> Res {
        let [x, y, r] = nums([&x, &y, &r])?;
        c.circle(x, y, r);
        c.fill()
    });
    e.register_fn("fill_rect", |c: C, x: D, y: D, w: D, h: D, r: D| -> Res {
        c.rect(nums([&x, &y, &w, &h, &r])?);
        c.fill()
    });
    e.register_fn("fill_path", |c: C, data: &str| -> Res {
        c.cr.new_path();
        path(data)?.to_cairo(&c.cr);
        c.fill()
    });
    e.register_fn("stroke_path", |c: C, data: &str, width: D| -> Res {
        let width = num(&width)?;
        c.cr.new_path();
        path(data)?.to_cairo(&c.cr);
        c.stroke(width)
    });
    e.register_fn("line", |c: C, x1: D, y1: D, x2: D, y2: D, width: D| -> Res {
        let [x1, y1, x2, y2, width] = nums([&x1, &y1, &x2, &y2, &width])?;
        c.cr.new_path();
        c.cr.move_to(x1, y1);
        c.cr.line_to(x2, y2);
        c.stroke(width)
    });
    e.register_fn("arc", |c: C, x: D, y: D, r: D, from: D, to: D, width: D| -> Res {
        let [x, y, r, from, to, width] = nums([&x, &y, &r, &from, &to, &width])?;
        c.cr.new_path();
        // at most once around; the other way around is the same arc
        let (from, to) = (from.min(to), from.max(to).min(from.min(to) + 360.0));
        c.cr.arc(x, y, r.max(0.0), angle(from), angle(to));
        c.stroke(width)
    });
    e.register_fn("text", |c: C, text: &str, x: D, y: D, size: D| -> Res { c.text(text, nums([&x, &y, &size])?, "Cantarell Bold") });
    e.register_fn("text", |c: C, text: &str, x: D, y: D, size: D, font: &str| -> Res { c.text(text, nums([&x, &y, &size])?, font) });

    e.register_fn("label", |c: C, text: &str, x: D, y: D, width: D, size: D| -> Res { c.label(text, nums([&x, &y, &width, &size])?, "Cantarell") });
    e.register_fn("label", |c: C, text: &str, x: D, y: D, width: D, size: D, font: &str| -> Res { c.label(text, nums([&x, &y, &width, &size])?, font) });
    e.register_fn("image", |c: C, name: &str, x: D, y: D, w: D, h: D, r: D| -> Res<bool> { c.image(name, nums([&x, &y, &w, &h, &r])?) });
    e.register_fn("frame", |c: C, x: D, y: D, w: D, h: D, r: D| -> Res<bool> { c.frame(nums([&x, &y, &w, &h, &r])?) });
    e.register_fn("action", |c: C, name: &str, x: D, y: D, w: D, h: D| -> Res { c.action(name, None, nums([&x, &y, &w, &h])?) });
    e.register_fn("action", |c: C, name: &str, target: &str, x: D, y: D, w: D, h: D| -> Res { c.action(name, Some(target), nums([&x, &y, &w, &h])?) });

    e.register_fn("clip_circle", |c: C, x: D, y: D, r: D| -> Res {
        let [x, y, r] = nums([&x, &y, &r])?;
        c.circle(x, y, r);
        c.cr.clip();
        c.count()
    });
    e.register_fn("clip_rect", |c: C, x: D, y: D, w: D, h: D, r: D| -> Res {
        c.rect(nums([&x, &y, &w, &h, &r])?);
        c.cr.clip();
        c.count()
    });

    e.register_fn("save", |c: C| -> Res {
        if c.saves.get() >= MAX_SAVES {
            return fail(format!("more than {MAX_SAVES} saves without a restore"));
        }
        c.saves.set(c.saves.get() + 1);
        let _ = c.cr.save();
        Ok(())
    });
    e.register_fn("restore", |c: C| -> Res {
        let Some(left) = c.saves.get().checked_sub(1) else { return fail("restore without a save") };
        c.saves.set(left);
        let _ = c.cr.restore();
        Ok(())
    });
    e.register_fn("translate", |c: C, x: D, y: D| -> Res {
        let [x, y] = nums([&x, &y])?;
        c.transform(|cr| cr.translate(x, y))
    });
    e.register_fn("rotate", |c: C, degrees: D| -> Res {
        let degrees = num(&degrees)?;
        c.transform(|cr| cr.rotate(degrees.to_radians()))
    });
    e.register_fn("scale", |c: C, by: D| -> Res {
        let by = num(&by)?;
        c.scale(by, by)
    });
    e.register_fn("scale", |c: C, x: D, y: D| -> Res {
        let [x, y] = nums([&x, &y])?;
        c.scale(x, y)
    });
}

fn time(e: &mut Engine) {
    e.register_type_with_name::<Now>("Now");
    e.register_get("year", |n: &mut Now| n.0.year() as i64);
    e.register_get("month", |n: &mut Now| n.0.month() as i64);
    e.register_get("day", |n: &mut Now| n.0.day_of_month() as i64);
    e.register_get("weekday", |n: &mut Now| n.0.day_of_week() as i64);
    e.register_get("hour", |n: &mut Now| n.0.hour() as i64);
    e.register_get("minute", |n: &mut Now| n.0.minute() as i64);
    e.register_get("second", |n: &mut Now| n.0.seconds());
    e.register_get("unix", |n: &mut Now| n.0.to_unix());
    e.register_fn("format", |n: &mut Now, format: &str| -> Res<String> {
        n.0.format(format).map(Into::into).or_else(|_| fail(format!("\"{format}\" is not a time format")))
    });
}

fn helpers(e: &mut Engine) {
    type D = Dynamic;
    e.register_fn("clamp", |v: D, low: D, high: D| -> Res<f64> {
        let [v, low, high] = nums([&v, &low, &high])?;
        Ok(v.min(high).max(low))
    });
    e.register_fn("lerp", |a: D, b: D, x: D| -> Res<f64> {
        let [a, b, x] = nums([&a, &b, &x])?;
        Ok(a + (b - a) * x)
    });
    e.register_fn("ease", |x: D| -> Res<f64> {
        let x = num(&x)?.clamp(0.0, 1.0);
        Ok(x * x * (3.0 - 2.0 * x))
    });
    e.register_fn("cycle", |t: D, period: D| -> Res<f64> {
        let [t, period] = nums([&t, &period])?;
        if period <= 0.0 {
            return fail("a period is more than 0");
        }
        Ok((t / period).rem_euclid(1.0))
    });
    e.register_fn("wave", |t: D, period: D| -> Res<f64> {
        let [t, period] = nums([&t, &period])?;
        if period <= 0.0 {
            return fail("a period is more than 0");
        }
        Ok((1.0 - (t / period * TAU).cos()) / 2.0)
    });
}

const USAGE: &str = "usage: splash-shell --preview SCRIPT OUT.png [--widget small|medium|large] [--time SECONDS] [--data FILE.json] [--system FILE.json]";

/// `--preview`: one frame, for who writes a script. Needs no
/// display and no running shell.
pub fn render(args: &[String]) -> Result<(), String> {
    let [script, out, options @ ..] = args else { return Err(USAGE.into()) };
    PRINT.set(true);
    let (mut t, mut data, mut surface, mut known) = (0.0, Dynamic::UNIT, ICON, None);
    for option in options.chunks(2) {
        match option {
            [o, v] if o == "--time" => t = v.parse().ok().filter(|t: &f64| t.is_finite()).ok_or(format!("{v} is not a number of seconds"))?,
            [o, v] if o == "--data" => data = read_data(Path::new(v)).map_err(|e| format!("{v}: {e}"))?,
            [o, v] if o == "--system" => known = Some(read(Path::new(v)).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string())).map_err(|e| format!("{v}: {e}"))?),
            [o, v] if o == "--widget" => surface = crate::widgets::size(v).ok_or(USAGE)?,
            _ => return Err(USAGE.into()),
        }
    }
    let wrong = |e: String| format!("{script}: {e}");
    let path = Path::new(script);
    let loaded = read(path).and_then(|s| Script::parse(&s)).map_err(wrong)?;
    if !loaded.draws(&surface) {
        return Err(wrong(if surface == ICON { "no function icon(c, ctx)".into() } else { format!("no {} widget", surface.size) }));
    }
    let scale = if surface == ICON { 4.0 } else { 2.0 };
    let (width, height) = (surface.width * scale as i32, surface.height * scale as i32);
    let now = glib::DateTime::now_local().map_err(|e| e.to_string())?;
    let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).map_err(|e| e.to_string())?;
    {
        let cr = cairo::Context::new(&image).map_err(|e| e.to_string())?;
        let folder = path.parent().unwrap_or(Path::new("."));
        if let Some(face) = loaded.face.as_ref().filter(|_| surface == ICON) {
            let face = pictures::find(folder, face).map_err(wrong)?;
            let face = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(face, width, height, true).map_err(|e| wrong(e.to_string()))?;
            cr.set_source_pixbuf(&face, 0.0, 0.0);
            let _ = cr.paint();
        }
        let known = loaded.needs.iter().filter_map(|n| Some((n.clone(), known.as_ref()?.get(n)?.clone()))).collect();
        // the pictures that come with the script
        let pictures = Some(Rc::new(Pictures::new(vec![folder.to_path_buf()])));
        let rate = loaded.rate(&surface, data.clone(), true).map_err(wrong)?;
        if loaded.has_rate {
            eprintln!("fps {rate}");
        }
        let actions = loaded.draw(&cr, Frame { surface, scale, pixels: 1.0, t, now: &now, data, known, pictures, renderer: None }).map_err(wrong)?;
        for Action { name, target, area: [left, top, right, bottom] } in actions {
            eprintln!("action {name} {}at {left:.0},{top:.0} to {right:.0},{bottom:.0}", target.map(|t| format!("\"{t}\" ")).unwrap_or_default());
        }
    }
    let stride = image.stride() as usize;
    let data = glib::Bytes::from(&*image.data().map_err(|e| e.to_string())?);
    gdk::MemoryTexture::new(width, height, gdk::MemoryFormat::B8g8r8a8Premultiplied, &data, stride)
        .save_to_png(out)
        .map_err(|e| format!("{out}: {e}"))
}

/// A file that is read again when it changes. What is wrong with it is
/// reported once.
struct Watched<T> {
    path: PathBuf,
    seen: RefCell<Option<(Stamp, Option<T>)>>,
}

impl<T: Clone> Watched<T> {
    fn new(path: PathBuf) -> Self {
        Watched { path, seen: RefCell::default() }
    }

    fn get(&self, load: impl Fn(&Path) -> Result<T, String>) -> Option<T> {
        let changed = self.stamp()?;
        if let Some((seen, value)) = &*self.seen.borrow() {
            if *seen == changed {
                return value.clone();
            }
        }
        let value = load(&self.path).map_err(|e| self.report(&e)).ok();
        *self.seen.borrow_mut() = Some((changed, value.clone()));
        value
    }

    fn stamp(&self) -> Option<Stamp> {
        std::fs::metadata(&self.path).and_then(|m| stamp(&m)).ok()
    }

    fn report(&self, error: &str) {
        eprintln!("splash-shell: live icon {}: {error}", self.path.display());
    }
}

/// The script of an app and what goes with it.
pub struct Source {
    /// its desktop file, without .desktop
    pub id: String,
    /// whose D-Bus names it may use: the Flatpak's, or the same
    owner: String,
    script: Watched<Rc<Script>>,
    data: Watched<Dynamic>,
    pub pictures: Rc<Pictures>,
}

impl Source {
    fn new(id: &str, owner: &str, script: PathBuf, data: PathBuf) -> Source {
        // what the app wrote, then what it came with
        let pictures = Rc::new(Pictures::new([&data, &script].iter().filter_map(|p| p.parent()).map(Path::to_path_buf).collect()));
        Source { id: id.into(), owner: owner.into(), script: Watched::new(script), data: Watched::new(data), pictures }
    }

    /// None when it is wrong.
    pub fn script(&self) -> Option<Rc<Script>> {
        self.script.get(|path| {
            let script = Script::parse(&read(path)?)?;
            match &script.renderer {
                Some(name) if !renderer::is_own(&self.owner, name) => Err(format!("RENDERER must be {}, or begin with that and a dot", self.owner)),
                _ => Ok(Rc::new(script)),
            }
        })
    }

    /// The picture in the folder of the script that the icon is drawn on.
    pub fn face(&self, script: &Script) -> Result<Option<PathBuf>, String> {
        let folder = self.script.path.parent().expect("a folder");
        script.face.as_ref().map(|name| pictures::find(folder, name)).transpose()
    }

    /// Is there another script than the one that script() gave?
    pub fn script_changed(&self) -> bool {
        self.script.stamp() != self.script.seen.borrow().as_ref().map(|(stamp, _)| *stamp)
    }

    /// What of the system this app may know.
    pub fn known(&self, script: &Script) -> Vec<(String, serde_json::Value)> {
        sources::get(&self.id, &script.needs)
    }

    /// `()` without (usable) data.
    pub fn data(&self) -> Dynamic {
        self.data.get(read_data).unwrap_or_default()
    }

    /// No more of this script until its file changes.
    pub fn give_up(&self, error: &str) {
        if let Some((_, script)) = &mut *self.script.seen.borrow_mut() {
            if script.take().is_some() {
                self.script.report(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on<'a>(surface: Surface, now: &'a glib::DateTime) -> Frame<'a> {
        let data = dynamic(serde_json::json!({ "level": 0.5, "name": "x", "list": [1, null] }));
        Frame { surface, scale: 1.0, pixels: 1.0, t: 1.5, now, data, known: vec![("battery".into(), serde_json::json!({ "level": 0.25 }))], pictures: None, renderer: None }
    }

    fn at() -> glib::DateTime {
        glib::DateTime::new(&glib::TimeZone::utc(), 2026, 12, 12, 15, 30, 12.5).unwrap()
    }

    fn frame(source: &str) -> Result<Vec<u8>, String> {
        let script = Script::parse(&format!("const API = 1; {source}"))?;
        let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, 128, 128).unwrap();
        {
            let cr = cairo::Context::new(&s).unwrap();
            let now = at();
            let r = script.draw(&cr, on(ICON, &now));
            cr.status().expect("the shell's context stays usable");
            r?;
        }
        let data = s.data().unwrap().to_vec();
        Ok(data)
    }

    fn body(code: &str) -> Result<Vec<u8>, String> {
        frame(&format!("fn icon(c, ctx) {{ {code} }}"))
    }

    /// Blue, green, red, alpha.
    fn pixel(data: &[u8], x: usize, y: usize) -> [u8; 4] {
        data[(y * 128 + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn draws_everything() {
        let d = body(r##"c.color("#ff0000"); c.fill_rect(8, 8, 112, 112.0, 0); c.color("white", 0.5); c.fill_circle(64, 64, 10)"##).unwrap();
        assert_eq!(pixel(&d, 20, 20), [0, 0, 255, 255]);
        assert_eq!(pixel(&d, 2, 2), [0, 0, 0, 0]);
        assert!((126..130).contains(&pixel(&d, 64, 64)[0]));
        for code in [
            r##"c.gradient(0, 0, 0, 128, "#fff", "#000"); c.fill_path("M10 10h100v100h-100z")"##,
            r##"c.stroke_path("M10 64L118 64", 8)"##,
            "c.line(10, 64, 118, 64, 8.5)",
            "c.arc(64, 64, 30, 0, 270, 6)",
            r##"c.text("Hi", 64, 64, 40); c.text(ctx.now.format("%H:%M"), 64, 100, 20, "Sans Bold")"##,
            "c.save(); c.translate(64, 64); c.rotate(45); c.scale(2); c.scale(1, 0.5); c.fill_rect(-10, -10, 20, 20, 3); c.restore()",
            r##"c.label("a long label that does not fit in here", 10, 64, 90, 20); c.label("b", 10, 90, 90, 20, "Sans")"##,
            "c.clip_circle(64, 64, 20); c.clip_rect(0, 0, 128, 64, 0); c.fill_rect(0, 0, 128, 128, 0)",
        ] {
            let d = body(code).unwrap_or_else(|e| panic!("{code}: {e}"));
            assert!(d.iter().filter(|b| **b > 128).count() > 100, "{code}");
        }
    }

    #[test]
    fn knows_the_time() {
        body(
            r#"let now = ctx.now; if now.year != 2026 || now.month != 12 || now.day != 12 || now.weekday != 6 || now.hour != 15
                || now.minute != 30 || now.second != 12.5 || ctx.t != 1.5 || now.unix != 1797089412 || now.format("%H:%M") != "15:30" { throw "wrong" }"#,
        )
        .unwrap();
    }

    #[test]
    fn knows_its_data() {
        body(
            r#"let d = ctx.data; if d.level != 0.5 || d.name != "x" || d.list[0] != 1 || d.list[1] != () || d.other != ()
                || ctx.system.battery.level != 0.25 || ctx.system.media != () || ctx.surface != "icon" || ctx.size != "" || ctx.width != 128 || ctx.height != 128 { throw "wrong" }"#,
        )
        .unwrap();
        let home = Path::new("/home/a");
        let user = home.join(".local/share");
        assert_eq!(data("org.x.App", None, &user, home), user.join("splashos/live/org.x.App/data.json"));
        assert_eq!(data("org.x.App", Some("org.x.App"), &user, home), home.join(".var/app/org.x.App/data/splashos/live/org.x.App/data.json"));
    }

    #[test]
    fn helpers_and_constants() {
        let d = frame(
            r#"const FPS = 24; const RED = "red";
               fn half(x) { x / 2.0 }
               fn icon(c, ctx) {
                   if clamp(5, 0, 1) != 1.0 || lerp(0, 10, 0.5) != 5.0 || ease(2) != 1.0 || ease(0.5) != 0.5 { throw "a" }
                   if cycle(5, 4) != 0.25 || cycle(-1, 4) != 0.75 || wave(0, 2) != 0.0 || wave(1, 2) != 1.0 { throw "b" }
                   c.color(global::RED);
                   c.fill_circle(64, 64, half(40));
               }"#,
        )
        .unwrap();
        assert_eq!(pixel(&d, 64, 64), [0, 0, 255, 255]);
    }

    #[test]
    fn frame_rate() {
        let fps = |s: &str| Script::parse(&format!("const API = 1; {s} fn icon(c, ctx) {{}}")).map(|s| s.fps);
        assert_eq!(fps(""), Ok(1));
        assert_eq!(fps("const FPS = 24;"), Ok(24));
        assert_eq!(fps("const FPS = 500;"), Ok(30));
        assert_eq!(fps("const FPS = 0;"), Ok(1));
        assert!(fps("const FPS = 1.5;").is_err());
        let rate_with = |s: &str, on: bool, animate: bool| {
            let script = Script::parse(&format!("const API = 1; const FPS = 7; {s} fn icon(c, ctx) {{}}")).unwrap();
            script.rate(&ICON, dynamic(serde_json::json!({ "on": on })), animate)
        };
        let rate = |s: &str, on: bool| rate_with(s, on, true);
        assert_eq!(rate("", true), Ok(7));
        let smooth = "fn fps(ctx) { if ctx.data.on && ctx.surface == \"icon\" { 90 } else { 0 } }";
        assert_eq!((rate(smooth, true), rate(smooth, false)), (Ok(30), Ok(1)));
        // animations off: an animation stands still, what the user chose does not
        assert_eq!((rate_with("", true, false), rate_with(smooth, true, false), rate_with(smooth, false, false)), (Ok(1), Ok(30), Ok(1)));
        assert!(rate("fn fps(ctx) { \"fast\" }", true).is_err());
        assert!(rate("fn fps(ctx) { loop {} }", true).is_err());
        assert!(Script::parse("fn icon(c, ctx) {}").is_err(), "for which API?");
        assert!(Script::parse("const API = 2; fn icon(c, ctx) {}").is_err(), "made for a newer shell");
        let face = |s: &str| Script::parse(&format!("const API = 1; {s} fn icon(c, ctx) {{}}")).map(|s| s.face);
        assert_eq!(face(""), Ok(None));
        assert_eq!(face(r#"const FACE = "face.svg";"#), Ok(Some("face.svg".into())));
        assert!(face("const FACE = 1;").is_err());
    }

    /// All of these end in an error: soon, and without harm to what is
    /// drawn next.
    #[test]
    fn scripts_are_kept_in() {
        let start = std::time::Instant::now();
        for code in [
            "loop {}",
            "sleep(60)",
            "sleep(60.0)",
            r#"eval("1")"#,
            r#"import "x" as x;"#,
            r#"let s = "xxxxxxxx"; loop { s += s }"#,
            "let a = []; loop { a.push(a) }",
            "loop { c.fill_rect(0, 0, 128, 128, 0) }",
            "loop { c.save() }",
            "c.restore()",
            "c.save(); c.scale(0); c.scale(0); c.scale(0); c.scale(0)",
            "c.fill_circle(0.0 / 0.0, 0, 1)",
            "c.line(0, 0, 1.0 / 0.0, 0, 1)",
            r#"c.fill_circle("a", 0, 1)"#,
            r#"c.color("no colour")"#,
            r#"c.fill_path("no path")"#,
            r#"c.text("a", 64, 64, 5000)"#,
            "c.frame(0, 0, 10, 10, 0)",
            r#"c.label("a", 0, 0, 10, 500)"#,
            r#"loop { c.action("a", 0, 0, 1, 1) }"#,
            "cycle(ctx.t, 0)",
            "no_such_function()",
        ] {
            assert!(body(code).is_err(), "{code}");
        }
        assert!(frame("fn f() { f() } fn icon(c, ctx) { f() }").is_err());
        assert!(frame("fn icon(c) {}").is_err());
        assert!(frame("fn icon(c, ctx) {").is_err());
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        // forgotten saves are cleaned up
        body("c.save(); c.save(); c.translate(500, 0)").unwrap();
    }

    #[test]
    fn widgets_and_their_actions() {
        let [small, medium, _] = crate::widgets::SIZES;
        let script = Script::parse(
            r#"const API = 1; const WIDGET_SIZES = ["medium"]; const NEEDS = ["battery"];
               fn widget(c, ctx) {
                   if ctx.surface != "desktop" || ctx.size != "medium" || ctx.width != 336 { throw "wrong" }
                   c.action("a", 10, 20, 30, 40);
                   c.translate(100, 100);
                   c.scale(2);
                   c.action("b", "7", 0, 0, 10, 10);
               }"#,
        )
        .unwrap();
        assert!(script.draws(&medium) && !script.draws(&small) && !script.draws(&ICON));
        assert_eq!(script.needs, ["battery"]);
        let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 10, 10).unwrap();
        let cr = cairo::Context::new(&s).unwrap();
        // where GTK put the widget in the window does not matter
        cr.translate(33.0, 44.0);
        let now = at();
        let actions = script.draw(&cr, Frame { scale: 1.5, ..on(medium, &now) }).unwrap();
        let named = |x, y| actions.iter().rev().find(|a| a.contains(x, y)).map(|a| (a.name.as_str(), a.target.as_deref()));
        assert_eq!(named(11.0, 21.0), Some(("a", None)));
        assert_eq!(named(119.0, 119.0), Some(("b", Some("7"))));
        assert_eq!(named(121.0, 119.0), None);
        assert_eq!(named(9.0, 21.0), None);

        let sizes = |s: &str| Script::parse(&format!("const API = 1; {s}")).map(|s| s.widget_sizes);
        assert_eq!(sizes("fn widget(c, ctx) {}"), Ok(vec!["small".to_string()]));
        assert_eq!(sizes("fn icon(c, ctx) {}"), Ok(vec![]));
        assert!(sizes(r#"const WIDGET_SIZES = ["small"]; fn icon(c, ctx) {}"#).is_err());
        assert!(sizes("const WIDGET_SIZES = [1]; fn widget(c, ctx) {}").is_err());
    }

    #[test]
    fn where_scripts_are() {
        let paths = |desktop: &str, flatpak| {
            scripts("org.x.App", Some(Path::new(desktop)), flatpak, Path::new("/home/a/.local/share"), &["/usr/share".into()])
                .iter()
                .map(|p| p.to_string_lossy().replace("splashos/live/org.x.App/main.rhai", "*"))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths("/usr/share/applications/org.x.App.desktop", None), ["/home/a/.local/share/*", "/usr/share/*"]);
        assert_eq!(
            paths("/var/lib/flatpak/exports/share/applications/org.x.App.desktop", Some("org.x.App")),
            ["/home/a/.local/share/*", "/var/lib/flatpak/app/org.x.App/current/active/files/share/*", "/usr/share/*"]
        );
    }

    #[test]
    fn a_source_is_read_again_when_it_changes() {
        let file = std::env::temp_dir().join(format!("splash-live-icon-{}.rhai", std::process::id()));
        let write = |text: &str, at| {
            let text = format!("const API = 1; {text}");
            std::fs::write(&file, text).unwrap();
            let f = std::fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
        };
        let json = file.with_extension("json");
        let source = Source::new("org.x.App", "org.x.App", file.clone(), json.clone());
        assert!(source.data().is_unit());
        std::fs::write(&json, r#"{"n": 3}"#).unwrap();
        assert_eq!(source.data().to_string(), r#"#{"n": 3}"#);
        std::fs::remove_file(&json).unwrap();
        write("fn icon(", 1);
        assert!(source.script().is_none());
        write("fn icon(c, ctx) {}", 2);
        assert!(source.script().is_some());
        source.give_up("test");
        assert!(source.script().is_none());
        assert!(!source.script_changed());
        write("const FPS = 9; fn icon(c, ctx) {}", 3);
        assert!(source.script_changed());
        assert_eq!(source.script().unwrap().fps, 9);
        assert_eq!(source.face(&Script::parse("const API = 1; fn icon(c, ctx) {}").unwrap()), Ok(None));
        for face in ["none.svg", "../x.svg"] {
            let script = Script::parse(&format!("const API = 1; const FACE = \"{face}\"; fn icon(c, ctx) {{}}")).unwrap();
            assert!(source.face(&script).is_err(), "{face}");
        }
        // nobody else's renderer
        write(r#"const RENDERER = "org.x.App.Renderer"; fn icon(c, ctx) { c.frame(0, 0, 9, 9, 0) }"#, 4);
        assert!(source.script().is_some());
        write(r#"const RENDERER = "org.freedesktop.systemd1"; fn icon(c, ctx) {}"#, 5);
        assert!(source.script().is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(source.script().is_none());
    }
}
