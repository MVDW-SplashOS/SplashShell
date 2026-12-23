//! Frames that an app draws itself, with whatever it likes, in a process of
//! its own (`const RENDERER` and `c.frame(..)` in its script).
//!
//! The app owns a D-Bus name, with the object that goes with it
//! (org.x.App.Renderer: /org/x/App/Renderer), that has
//!
//!     interface com.splashos.Renderer1
//!       Render(in a{sv} request, out h pixels, out a{sv} about)
//!       Stop(in u id)
//!
//! The shell asks for a frame when it draws, at most one at a time, and
//! draws the newest one it has: it never waits for the app, and an icon or
//! widget that is not drawn asks for nothing. The pixels are read (not
//! mapped: the app could shorten the file under our feet) and copied, so
//! the app can use its buffer again at the next Render.

use crate::pictures::Pixels;
use gtk::prelude::*;
use gtk::{cairo, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::time::{Duration, Instant};

const INTERFACE: &str = "com.splashos.Renderer1";
const MAX_SIDE: i32 = 2048;
/// The first frame also starts the app, and so may one after a pause: it is
/// right for a renderer to stop when nobody asks for anything.
const FIRST_MS: i32 = 20_000;
const NEXT_MS: i32 = 2_000;
const PAUSE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(10);

pub struct Renderer {
    name: String,
    path: String,
    id: u32,
    redraw: Box<dyn Fn()>,
    frame: RefCell<Option<cairo::ImageSurface>>,
    busy: Cell<bool>,
    last: Cell<Option<Instant>>,
    not_before: Cell<Option<Instant>>,
}

pub struct Request {
    pub surface: &'static str,
    pub size: &'static str,
    pub width: i32,
    pub height: i32,
    pub time: f64,
}

/// May an app with this id have a renderer of this name? Its own names
/// only: the shell must not wake up others for it.
pub fn is_own(app: &str, name: &str) -> bool {
    gio::dbus_is_name(name) && !name.starts_with(':') && (name == app || name.strip_prefix(app).is_some_and(|r| r.starts_with('.')))
}

impl Renderer {
    /// `redraw` runs when there is a first frame, or none any more.
    pub fn new(name: &str, redraw: impl Fn() + 'static) -> Rc<Renderer> {
        thread_local!(static LAST: Cell<u32> = const { Cell::new(0) });
        LAST.set(LAST.get().wrapping_add(1));
        Rc::new(Renderer {
            name: name.into(),
            path: format!("/{}", name.replace('.', "/").replace('-', "_")),
            id: LAST.get(),
            redraw: Box::new(redraw),
            frame: RefCell::default(),
            busy: Cell::new(false),
            last: Cell::new(None),
            not_before: Cell::new(None),
        })
    }

    /// The newest frame, and ask for the next.
    pub fn frame(self: &Rc<Self>, r: Request) -> Option<cairo::ImageSurface> {
        if !self.busy.get() && self.not_before.get().is_none_or(|t| Instant::now() >= t) {
            self.busy.set(true);
            let (width, height) = (r.width.clamp(1, MAX_SIDE), r.height.clamp(1, MAX_SIDE));
            let request: HashMap<&str, glib::Variant> = HashMap::from([
                ("id", self.id.to_variant()),
                ("surface", r.surface.to_variant()),
                ("size", r.size.to_variant()),
                ("width", width.to_variant()),
                ("height", height.to_variant()),
                ("time", r.time.to_variant()),
            ]);
            let timeout = if self.last.get().is_some_and(|l| l.elapsed() < PAUSE) { NEXT_MS } else { FIRST_MS };
            let (weak, name, path) = (Rc::downgrade(self), self.name.clone(), self.path.clone());
            glib::spawn_future_local(async move {
                let result = ask(&name, &path, &(request,).to_variant(), timeout, width, height).await;
                if let Some(this) = weak.upgrade() {
                    this.answered(result);
                }
            });
        }
        self.frame.borrow().clone()
    }

    fn answered(&self, result: Result<Pixels, String>) {
        self.busy.set(false);
        let had = self.frame.borrow().is_some();
        match result {
            Ok(pixels) => {
                self.last.set(Some(Instant::now()));
                self.frame.replace(pixels.surface());
            }
            Err(e) => {
                eprintln!("splash-shell: live icon renderer {}: {e}", self.name);
                self.last.set(None);
                self.not_before.set(Some(Instant::now() + RETRY));
                self.frame.take();
            }
        }
        if had != self.frame.borrow().is_some() {
            (self.redraw)();
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // also when the first frame is still on its way; but nobody is
        // started for this
        let (name, path, id) = (self.name.clone(), self.path.clone(), self.id);
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |bus| {
            if let Ok(bus) = bus {
                bus.call(Some(&name), &path, INTERFACE, "Stop", Some(&(id,).to_variant()), None, gio::DBusCallFlags::NO_AUTO_START, NEXT_MS, gio::Cancellable::NONE, |_| {});
            }
        });
    }
}

async fn ask(name: &str, path: &str, request: &glib::Variant, timeout: i32, width: i32, height: i32) -> Result<Pixels, String> {
    let error = |e: glib::Error| e.message().to_string();
    let bus = gio::bus_get_future(gio::BusType::Session).await.map_err(error)?;
    let reply = glib::VariantTy::new("(ha{sv})").expect("a type");
    let (reply, fds) = bus
        .call_with_unix_fd_list_future(Some(name), path, INTERFACE, "Render", Some(request), Some(reply), gio::DBusCallFlags::NONE, timeout, None::<&gio::UnixFDList>)
        .await
        .map_err(error)?;
    let index = reply.child_value(0).get::<glib::variant::Handle>().map_or(-1, |h| h.0);
    let about: HashMap<String, glib::Variant> = reply.child_value(1).get().unwrap_or_default();
    let stride = about.get("stride").and_then(|s| s.get::<i32>()).unwrap_or(width * 4);
    let fds = fds.ok_or("no pixels")?;
    let fd = fds.get(index).map_err(error)?;
    // SAFETY: get() gives us our own copy of the descriptor
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    gio::spawn_blocking(move || pixels(&file, width, height, stride)).await.map_err(|_| "reading the pixels failed".to_string())?
}

fn pixels(file: &std::fs::File, width: i32, height: i32, stride: i32) -> Result<Pixels, String> {
    let row = width as usize * 4;
    let stride = usize::try_from(stride).ok().filter(|s| (row..=row + 4096).contains(s)).ok_or(format!("a stride of {stride}"))?;
    // a pipe could keep us waiting
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("the pixels are not in a file or memfd".into());
    }
    let mut data = vec![0; row * height as usize];
    for (y, line) in data.chunks_exact_mut(row).enumerate() {
        file.read_exact_at(line, (y * stride) as u64).map_err(|_| format!("fewer pixels than {width} x {height}"))?;
    }
    Ok(Pixels { width, height, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_own_names() {
        assert!(is_own("org.x.App", "org.x.App"));
        assert!(is_own("org.x.App", "org.x.App.Renderer"));
        for other in ["org.x.Apple", "org.freedesktop.systemd1", "org.x.App..a", ":1.5", "org.x"] {
            assert!(!is_own("org.x.App", other), "{other}");
        }
    }

    #[test]
    fn reads_pixels() {
        let path = std::env::temp_dir().join(format!("splash-renderer-{}", std::process::id()));
        // 2 x 2 with 4 bytes after every row
        std::fs::write(&path, [1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0, 3, 3, 3, 3, 4, 4, 4, 4]).unwrap();
        let f = std::fs::File::open(&path).unwrap();
        assert_eq!(pixels(&f, 2, 2, 12).unwrap().data, [1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]);
        for (w, h, stride) in [(2, 3, 12), (2, 2, 4), (2, 2, -12), (2, 2, i32::MAX)] {
            assert!(pixels(&f, w, h, stride).is_err(), "{w} {h} {stride}");
        }
        std::fs::remove_file(&path).unwrap();
        let (pipe, _keep) = std::io::pipe().unwrap();
        assert!(pixels(&std::fs::File::from(OwnedFd::from(pipe)), 2, 2, 8).is_err());
    }
}
