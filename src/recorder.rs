//! Records a monitor, or a part of it, as GNOME does: VP8 in WebM, at most 30
//! pictures a second, without sound, into Videos/Screencasts. A thread takes
//! the pictures (src/capture.rs), only when something on the screen changed,
//! and ffmpeg makes the film.

use crate::capture::{Camera, Frame, Order, Region};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PICTURE: Duration = Duration::from_nanos(1_000_000_000 / 30);
/// Asked this much before it is due: it comes with the next refresh of the
/// screen, or the one after (a pointer that moves only counts from then on).
const EARLY: Duration = Duration::from_millis(20);
/// A picture at least this often: a film of a still screen can be wound.
const STILL: Duration = Duration::from_secs(1);

/// How ffmpeg writes the film: the ending and the options.
type Encoder = (&'static str, &'static [&'static str]);

/// The first one ffmpeg has.
const ENCODERS: [Encoder; 2] = [
    ("webm", &["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "6", "-crf", "12", "-qmin", "8", "-qmax", "50", "-b:v", "12M", "-static-thresh", "1000", "-g", "300", "-threads", "4"]),
    ("mp4", &["-c:v", "mpeg4", "-q:v", "3", "-g", "150", "-movflags", "+faststart"]),
];

/// The one that works on this computer; asked once.
fn encoder() -> Option<Encoder> {
    static WORKS: OnceLock<Option<Encoder>> = OnceLock::new();
    *WORKS.get_or_init(|| {
        ENCODERS.into_iter().find(|(_, options)| {
            Command::new("ffmpeg")
                .args(["-v", "quiet", "-nostdin", "-f", "lavfi", "-i", "color=s=64x64:r=30:d=0.1"])
                .args(*options)
                .args(["-f", "null", "-"])
                .stdin(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    })
}

fn ffmpeg(first: &Frame, options: &[&str], to: &Path) -> std::io::Result<Child> {
    let mut filters = first.turn.filters();
    // half as many colours as pixels: even sides
    filters.push("crop=trunc(iw/2)*2:trunc(ih/2)*2:0:0");
    filters.push("format=yuv420p");
    let order = if first.order == Order::Bgrx { "bgr0" } else { "rgb0" };
    Command::new("ffmpeg")
        .args(["-v", "error", "-n", "-f", "rawvideo", "-pixel_format", order, "-framerate", "1000", "-use_wallclock_as_timestamps", "1"])
        .args(["-video_size", &format!("{}x{}", first.width, first.height), "-i", "pipe:0"])
        .args(["-vf", &filters.join(","), "-fps_mode", "vfr", "-enc_time_base", "1/1000"])
        .args(options)
        .arg(to)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
}

/// What is recorded.
#[derive(Clone, Debug)]
pub struct What {
    /// the monitor's connector
    pub monitor: String,
    pub region: Option<Region>,
    pub pointer: bool,
}

/// Until `stop`; the film is `base` with an ending, which is returned.
fn film(what: &What, base: &Path, stop: &AtomicBool) -> Result<PathBuf, String> {
    let (ending, options) = encoder().ok_or("ffmpeg is missing, or it cannot write videos")?;
    let to = base.with_file_name(format!("{}.{ending}", base.file_name().unwrap_or_default().to_string_lossy()));
    let mut camera = Camera::new()?;
    let mut asked = Some(camera.ask(&what.monitor, what.region, what.pointer, false)?);
    if !camera.wait(Duration::from_secs(3))? {
        return Err(format!("no picture of {}", what.monitor));
    }
    let mut last = camera.read(&what.monitor)?;
    let mut child = ffmpeg(&last, options, &to).map_err(|e| format!("ffmpeg: {e}"))?;
    let mut pipe = child.stdin.take().expect("piped");
    // whole pictures go through it
    let _ = rustix::pipe::fcntl_setpipe_size(&pipe, 1 << 20);
    let mut problem = None;
    let mut wrote = Instant::now();
    let mut due = wrote;
    let mut ok = pipe.write_all(&last.data).is_ok();
    while ok && !stop.load(Ordering::Relaxed) {
        // thirty a second on the whole; what is late is not caught up with
        due = (due + PICTURE).max(Instant::now());
        std::thread::sleep((due - EARLY).saturating_duration_since(Instant::now()));
        // one at a time
        drop(asked.take());
        asked = match camera.ask(&what.monitor, what.region, what.pointer, true) {
            Ok(f) => Some(f),
            Err(e) => {
                problem = Some(e);
                break;
            }
        };
        loop {
            match camera.wait(Duration::from_millis(100)) {
                Ok(true) => {
                    match camera.read(&what.monitor) {
                        // another resolution: the film ends here
                        Ok(f) if (f.width, f.height, f.turn) != (last.width, last.height, last.turn) => ok = false,
                        Ok(f) => last = f,
                        Err(e) => (problem, ok) = (Some(e), false),
                    }
                    break;
                }
                Ok(false) if stop.load(Ordering::Relaxed) => break,
                Ok(false) if wrote.elapsed() >= STILL => {
                    ok = pipe.write_all(&last.data).is_ok();
                    wrote = Instant::now();
                    if !ok {
                        break;
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    (problem, ok) = (Some(e), false);
                    break;
                }
            }
        }
        if ok {
            wrote = Instant::now();
            // also at the end: the film lasts until now
            ok = pipe.write_all(&last.data).is_ok();
        }
    }
    drop(asked);
    drop(pipe);
    let mut said = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut said);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() || !to.exists() {
        return Err(said.lines().last().unwrap_or("ffmpeg stopped").to_string());
    }
    // what was recorded until something went wrong is kept
    if let Some(p) = problem {
        eprintln!("splash-shell: the recording ended early: {p}");
    }
    Ok(to)
}

type Changed = Box<dyn Fn(Option<u64>)>;

/// One recording at a time.
#[derive(Default)]
pub struct Recorder {
    stop: RefCell<Option<Arc<AtomicBool>>>,
    began: Cell<Option<Instant>>,
    changed: RefCell<Vec<Changed>>,
}

impl Recorder {
    /// `f(seconds)` while it records, `f(None)` when it is over.
    pub fn connect_changed(&self, f: impl Fn(Option<u64>) + 'static) {
        self.changed.borrow_mut().push(Box::new(f));
    }

    fn tell(&self) {
        let seconds = self.began.get().map(|t| t.elapsed().as_secs());
        self.changed.borrow().iter().for_each(|f| f(seconds));
    }

    pub fn active(&self) -> bool {
        self.stop.borrow().is_some()
    }

    /// `base` is the file without its ending; `done` gets the file or what
    /// went wrong.
    pub fn start(self: &Rc<Self>, what: What, base: PathBuf, done: impl FnOnce(Result<PathBuf, String>) + 'static) {
        if self.active() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.stop.replace(Some(stop.clone()));
        self.began.set(Some(Instant::now()));
        self.tell();
        let me = self.clone();
        let mine = stop.clone();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            if mine.load(Ordering::Relaxed) {
                return glib::ControlFlow::Break;
            }
            me.tell();
            glib::ControlFlow::Continue
        });
        let me = self.clone();
        glib::spawn_future_local(async move {
            let flag = stop.clone();
            let r = gio::spawn_blocking(move || film(&what, &base, &flag)).await;
            // it may have ended by itself
            stop.store(true, Ordering::Relaxed);
            me.stop.replace(None);
            me.began.set(None);
            me.tell();
            done(r.unwrap_or_else(|_| Err("the recording broke off".into())));
        });
    }

    pub fn stop(&self) {
        if let Some(s) = self.stop.borrow().as_ref() {
            s.store(true, Ordering::Relaxed);
        }
        // the film may take a moment to be ready
        self.began.set(None);
        self.tell();
    }
}

/// 1:05, 1:02:03
pub fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!([0, 65, 3723].map(clock), ["0:00", "1:05", "1:02:03"]);
    }
}
