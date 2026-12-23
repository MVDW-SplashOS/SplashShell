//! For tests with a display: a pointer and keys (XTest) in the windows of
//! the test, which see them like the user's. Needs Xvfb, python3 and libXtst.

use gtk::prelude::*;
use gtk::{gio, glib, graphene};
use std::ffi::OsStr;
use std::time::{Duration, Instant};

/// Steps: "x,y" moves there, "+1"/"-1" a button, "k<keysym name>" a key,
/// "w<ms>" waits, "manage" makes the windows known.
const XTEST: &str = r#"
import ctypes, sys, time
x = ctypes.CDLL("libX11.so.6"); t = ctypes.CDLL("libXtst.so.6")
x.XOpenDisplay.restype = ctypes.c_void_p
d = ctypes.c_void_p(x.XOpenDisplay(None))
x.XStringToKeysym.restype = ctypes.c_ulong
at = [0, 0]
def move(tx, ty):
    n = 8
    for i in range(1, n + 1):
        t.XTestFakeMotionEvent(d, -1, int(at[0] + (tx - at[0]) * i / n), int(at[1] + (ty - at[1]) * i / n), 0)
        x.XFlush(d); time.sleep(0.012)
    at[:] = [tx, ty]
def manage():
    # what a window manager does: a drag only finds windows it knows of
    root, parent, kids, n = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_uint()
    x.XDefaultRootWindow.restype = ctypes.c_ulong
    x.XQueryTree(d, ctypes.c_ulong(x.XDefaultRootWindow(d)), ctypes.byref(root), ctypes.byref(parent), ctypes.byref(kids), ctypes.byref(n))
    x.XInternAtom.restype = ctypes.c_ulong
    a = ctypes.c_ulong(x.XInternAtom(d, b"WM_STATE", 0))
    for w in [ctypes.c_ulong(kids[i]) for i in range(n.value)]:
        g = [ctypes.c_uint() for _ in range(6)]
        x.XGetGeometry(d, w, ctypes.byref(root), *map(ctypes.byref, g))
        if g[2].value > 100:
            x.XChangeProperty(d, w, a, a, 32, 0, (ctypes.c_ulong * 2)(1, 0), 2)
            x.XSetInputFocus(d, w, 1, ctypes.c_ulong(0))
for s in sys.argv[1:]:
    if s == "manage": manage()
    elif s[0] in "+-": t.XTestFakeButtonEvent(d, int(s[1:]), s[0] == "+", 0)
    elif s[0] == "k":
        k = x.XKeysymToKeycode(d, ctypes.c_ulong(x.XStringToKeysym(s[1:].encode())))
        t.XTestFakeKeyEvent(d, k, 1, 0); t.XTestFakeKeyEvent(d, k, 0, 0)
    elif s[0] == "w": x.XFlush(d); time.sleep(int(s[1:]) / 1000)
    else: move(*map(int, s.split(",")))
    x.XFlush(d); time.sleep(0.03)
"#;

/// Run the main loop for this long.
pub fn settle(ms: u64) {
    let main = glib::MainLoop::new(None, false);
    let m = main.clone();
    glib::timeout_add_local_once(Duration::from_millis(ms), move || m.quit());
    main.run();
}

pub fn until(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(8), "waited in vain: {what}");
        settle(20);
    }
    settle(60);
}

pub fn hands(steps: &[String]) {
    let mut argv = vec![OsStr::new("python3"), OsStr::new("-c"), OsStr::new(XTEST)];
    argv.extend(steps.iter().map(OsStr::new));
    let p = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE).unwrap();
    let main = glib::MainLoop::new(None, false);
    let m = main.clone();
    p.wait_check_async(gio::Cancellable::NONE, move |r| {
        r.unwrap();
        m.quit();
    });
    main.run();
    settle(150);
}

/// The middle of a widget, as a step (the window is at 0,0).
pub fn at(w: &impl IsA<gtk::Widget>) -> String {
    let w = w.upcast_ref::<gtk::Widget>();
    let middle = graphene::Point::new(w.width() as f32 / 2.0, w.height() as f32 / 2.0);
    let p = w.compute_point(&w.root().expect("in a window"), &middle).unwrap();
    format!("{},{}", p.x() as i32, p.y() as i32)
}

pub fn click(w: &impl IsA<gtk::Widget>, button: u32) {
    hands(&[at(w), format!("+{button}"), format!("-{button}")]);
}

pub fn drag(from: &impl IsA<gtk::Widget>, to: &str) {
    let (x, y) = to.split_once(',').expect("a place");
    let near = format!("{},{}", x.parse::<i32>().unwrap() - 6, y);
    hands(&[at(from), "+1".into(), near, "w150".into(), to.into(), "w150".into(), "-1".into()]);
    settle(300);
}

pub fn key(name: &str) {
    hands(&[format!("k{name}")]);
}

/// Every widget of a kind below `root` that is on the screen.
pub fn every<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut out = Vec::new();
    let mut todo = vec![root.clone().upcast::<gtk::Widget>()];
    while let Some(w) = todo.pop() {
        if !w.is_mapped() {
            continue;
        }
        let mut child = w.last_child();
        while let Some(c) = child {
            child = c.prev_sibling();
            todo.push(c);
        }
        if let Ok(w) = w.downcast::<T>() {
            out.push(w);
        }
    }
    out
}

/// The one with this text, below a parent of a kind.
pub fn with_text<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, text: &str) -> Option<T> {
    every::<gtk::Label>(root).into_iter().filter(|l| l.text() == text).find_map(|l| l.ancestor(T::static_type())).and_downcast()
}

/// A picture of the window in $SPLASH_SHOTS, when that is set.
pub fn shot(window: &gtk::Window, name: &str) {
    let Some(dir) = std::env::var_os("SPLASH_SHOTS") else { return };
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
    if let (Some(node), Some(renderer)) = (snapshot.to_node(), window.renderer()) {
        renderer.render_texture(node, None).save_to_png(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

/// A window of 1280x800 at 0,0 in the shell's style.
pub fn window(child: &impl IsA<gtk::Widget>) -> gtk::Window {
    adw::init().unwrap();
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let css = gtk::CssProvider::new();
    css.load_from_string(&format!("{} window.test {{ background: linear-gradient(#27466e, #0d1424); }}", include_str!("style.css")));
    gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default().unwrap(), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let window = gtk::Window::builder().default_width(1280).default_height(800).decorated(false).child(child).css_classes(["test"]).build();
    window.present();
    settle(400);
    hands(&["manage".into()]);
    window
}
