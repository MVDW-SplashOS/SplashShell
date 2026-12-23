//! Pictures of the monitors and what is on the clipboard, over Wayland
//! protocols GTK does not speak: wlr-screencopy and wlr-data-control. Each
//! use has a connection of its own, for a thread of its own: none of this
//! waits on the main loop.

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output, wl_output::WlOutput, wl_registry, wl_seat::WlSeat, wl_shm, wl_shm::WlShm, wl_shm_pool::WlShmPool};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::data_control::v1::client::{zwlr_data_control_device_v1 as device, zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, zwlr_data_control_source_v1 as source};
use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1 as frame, zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1};

/// A monitor that is off gives no pictures.
const PATIENCE: Duration = Duration::from_secs(3);

/// The order of the bytes; the fourth one means nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Bgrx,
    Rgbx,
}

/// How a monitor is turned: its picture has to be turned back.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Turn {
    /// quarter turns
    pub quarters: u8,
    pub flipped: bool,
}

impl Turn {
    fn of(t: WEnum<wl_output::Transform>) -> Turn {
        let n = u32::from(match t {
            WEnum::Value(t) => t as u32,
            WEnum::Unknown(n) => n,
        });
        Turn { quarters: (n & 3) as u8, flipped: n & 4 != 0 }
    }

    /// The same for ffmpeg's `-vf`.
    pub fn filters(self) -> Vec<&'static str> {
        let mut f = match self.quarters {
            1 => vec!["transpose=clock"],
            2 => vec!["hflip", "vflip"],
            3 => vec!["transpose=cclock"],
            _ => vec![],
        };
        if self.flipped {
            f.push("hflip");
        }
        f
    }
}

/// What a monitor shows, as it comes from the compositor.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub order: Order,
    pub turn: Turn,
    /// four bytes a pixel, no padding
    pub data: Vec<u8>,
}

impl Frame {
    /// Upright, BGRA, solid.
    pub fn upright(self) -> Frame {
        let (w, h) = (self.width, self.height);
        let (nw, nh) = if self.turn.quarters % 2 == 1 { (h, w) } else { (w, h) };
        let mut data = if self.turn == Turn::default() {
            self.data
        } else {
            let mut out = vec![0; self.data.len()];
            for y in 0..nh {
                for x in 0..nw {
                    let x2 = if self.turn.flipped { nw - 1 - x } else { x };
                    let (sx, sy) = match self.turn.quarters {
                        0 => (x2, y),
                        1 => (y, h - 1 - x2),
                        2 => (w - 1 - x2, h - 1 - y),
                        _ => (w - 1 - y, x2),
                    };
                    let (from, to) = ((sy * w + sx) * 4, (y * nw + x) * 4);
                    out[to..to + 4].copy_from_slice(&self.data[from..from + 4]);
                }
            }
            out
        };
        for p in data.chunks_exact_mut(4) {
            if self.order == Order::Rgbx {
                p.swap(0, 2);
            }
            p[3] = 255;
        }
        Frame { width: nw, height: nh, order: Order::Bgrx, turn: Turn::default(), data }
    }
}

/// A part of a monitor, in its logical pixels.
pub type Region = (i32, i32, i32, i32);

#[derive(Default)]
struct State {
    outputs: Vec<(WlOutput, String, Turn)>,
    // the frame that is under way
    shape: Option<(wl_shm::Format, u32, u32, u32)>,
    told: bool,
    ready: bool,
    failed: bool,
    upside_down: bool,
}

/// A connection that takes pictures.
pub struct Camera {
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
    shm: WlShm,
    manager: ZwlrScreencopyManagerV1,
    memory: Option<Memory>,
}

struct Memory {
    file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
    shape: (wl_shm::Format, u32, u32, u32),
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

/// A frame that was asked for.
pub struct Pending(frame::ZwlrScreencopyFrameV1);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.destroy();
    }
}

fn connect<S>() -> Result<(Connection, GlobalList, EventQueue<S>), String>
where
    S: Dispatch<wl_registry::WlRegistry, GlobalListContents> + 'static,
{
    let c = Connection::connect_to_env().map_err(|e| format!("no Wayland: {e}"))?;
    let (globals, queue) = registry_queue_init::<S>(&c).map_err(|e| e.to_string())?;
    Ok((c, globals, queue))
}

/// Handles what comes in, for at most `wait`.
fn pump<S>(queue: &mut EventQueue<S>, state: &mut S, wait: Duration) -> Result<(), String> {
    if queue.dispatch_pending(state).map_err(|e| e.to_string())? > 0 {
        return Ok(());
    }
    queue.flush().map_err(|e| e.to_string())?;
    let Some(guard) = queue.prepare_read() else { return Ok(()) };
    let wait = Timespec { tv_sec: wait.as_secs() as i64, tv_nsec: wait.subsec_nanos() as i64 };
    let fd = guard.connection_fd();
    let ready = match poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&wait)) {
        Ok(n) => n > 0,
        Err(rustix::io::Errno::INTR) => false,
        Err(e) => return Err(e.to_string()),
    };
    if ready {
        guard.read().map_err(|e| e.to_string())?;
        queue.dispatch_pending(state).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Camera {
    pub fn new() -> Result<Camera, String> {
        let (_, globals, mut queue) = connect::<State>()?;
        let qh = queue.handle();
        let shm = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let manager = globals.bind(&qh, 3..=3, ()).map_err(|_| "the compositor gives no pictures of the screen".to_string())?;
        let mut state = State::default();
        for g in globals.contents().clone_list() {
            // 4: with the name
            if g.interface == WlOutput::interface().name && g.version >= 4 {
                let o = globals.registry().bind(g.name, 4, &qh, ());
                state.outputs.push((o, String::new(), Turn::default()));
            }
        }
        queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        Ok(Camera { queue, qh, state, shm, manager, memory: None })
    }

    /// Asks for a picture of the monitor `name` (its connector). With
    /// `changed` it comes when something on the screen did.
    pub fn ask(&mut self, name: &str, region: Option<Region>, pointer: bool, changed: bool) -> Result<Pending, String> {
        let output = self.state.outputs.iter().find(|o| o.1 == name).map(|o| o.0.clone()).ok_or_else(|| format!("no monitor {name}"))?;
        (self.state.shape, self.state.told, self.state.ready, self.state.failed, self.state.upside_down) = (None, false, false, false, false);
        let f = Pending(match region {
            Some((x, y, w, h)) => self.manager.capture_output_region(pointer as i32, &output, x, y, w, h, &self.qh, ()),
            None => self.manager.capture_output(pointer as i32, &output, &self.qh, ()),
        });
        let end = Instant::now() + PATIENCE;
        while !self.state.told {
            if self.state.failed || Instant::now() > end {
                return Err(format!("no picture of {name}"));
            }
            pump(&mut self.queue, &mut self.state, Duration::from_millis(100))?;
        }
        let shape = self.state.shape.ok_or("the compositor offers no shared memory")?;
        if self.memory.as_ref().is_none_or(|m| m.shape != shape) {
            let (format, w, h, stride) = shape;
            let size = stride as u64 * h as u64;
            let bytes = i32::try_from(size).map_err(|_| "the picture is too large")?;
            let fd = memfd_create("splash-capture", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?;
            ftruncate(&fd, size).map_err(|e| e.to_string())?;
            let pool = self.shm.create_pool(fd.as_fd(), bytes, &self.qh, ());
            let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, &self.qh, ());
            self.memory = Some(Memory { file: File::from(fd), pool, buffer, shape });
        }
        let buffer = &self.memory.as_ref().expect("made above").buffer;
        if changed {
            f.0.copy_with_damage(buffer);
        } else {
            f.0.copy(buffer);
        }
        Ok(f)
    }

    /// Waits for what was asked; false: not there yet.
    pub fn wait(&mut self, most: Duration) -> Result<bool, String> {
        let end = Instant::now() + most;
        loop {
            if self.state.failed {
                return Err("the compositor could not copy the screen".into());
            }
            if self.state.ready {
                return Ok(true);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            pump(&mut self.queue, &mut self.state, left)?;
        }
    }

    /// The picture that is ready, into `frame`.
    pub fn read(&self, name: &str) -> Result<Frame, String> {
        let m = self.memory.as_ref().ok_or("no picture")?;
        let (format, w, h, stride) = m.shape;
        use wl_shm::Format::*;
        let order = match format {
            Argb8888 | Xrgb8888 => Order::Bgrx,
            Abgr8888 | Xbgr8888 => Order::Rgbx,
            f => return Err(format!("the screen has pixels of a kind that is not known here: {f:?}")),
        };
        let (width, height, stride) = (w as usize, h as usize, stride as usize);
        let mut data = vec![0; width * height * 4];
        for (y, line) in data.chunks_exact_mut(width * 4).enumerate() {
            let y = if self.state.upside_down { height - 1 - y } else { y };
            m.file.read_exact_at(line, (y * stride) as u64).map_err(|e| e.to_string())?;
        }
        let turn = self.state.outputs.iter().find(|o| o.1 == name).map(|o| o.2).unwrap_or_default();
        Ok(Frame { width, height, order, turn, data })
    }

    /// The whole monitor, now.
    pub fn picture(&mut self, name: &str, pointer: bool) -> Result<Frame, String> {
        let _f = self.ask(name, None, pointer, false)?;
        if !self.wait(PATIENCE)? {
            return Err(format!("no picture of {name}"));
        }
        self.read(name)
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlOutput, ()> for State {
    fn event(s: &mut Self, o: &WlOutput, e: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(out) = s.outputs.iter_mut().find(|x| x.0 == *o) else { return };
        match e {
            wl_output::Event::Name { name } => out.1 = name,
            wl_output::Event::Geometry { transform, .. } => out.2 = Turn::of(transform),
            _ => {}
        }
    }
}

impl Dispatch<frame::ZwlrScreencopyFrameV1, ()> for State {
    fn event(s: &mut Self, _: &frame::ZwlrScreencopyFrameV1, e: frame::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            frame::Event::Buffer { format: WEnum::Value(format), width, height, stride } => s.shape = Some((format, width, height, stride)),
            frame::Event::BufferDone => s.told = true,
            frame::Event::Flags { flags: WEnum::Value(f) } => s.upside_down = f.contains(frame::Flags::YInvert),
            frame::Event::Ready { .. } => s.ready = true,
            frame::Event::Failed => s.failed = true,
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ZwlrScreencopyManagerV1);

// ---- the clipboard ---------------------------------------------------------
// GTK's needs a window of ours that has the keyboard; a shortcut that takes a
// picture right away has none.

struct Clip {
    png: std::sync::Arc<Vec<u8>>,
    gone: bool,
}

/// Puts a PNG on the clipboard. A thread hands it out until something else
/// is copied.
pub fn copy_png(png: Vec<u8>) {
    std::thread::spawn(move || {
        if let Err(e) = offer(png) {
            eprintln!("splash-shell: the screenshot is not on the clipboard: {e}");
        }
    });
}

fn offer(png: Vec<u8>) -> Result<(), String> {
    let (_c, globals, mut queue) = connect::<Clip>()?;
    let qh = queue.handle();
    let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| e.to_string())?;
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let source = manager.create_data_source(&qh, ());
    source.offer("image/png".into());
    let device = manager.get_data_device(&seat, &qh, ());
    device.set_selection(Some(&source));
    let mut clip = Clip { png: std::sync::Arc::new(png), gone: false };
    while !clip.gone {
        queue.blocking_dispatch(&mut clip).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Clip {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<source::ZwlrDataControlSourceV1, ()> for Clip {
    fn event(s: &mut Self, _: &source::ZwlrDataControlSourceV1, e: source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            source::Event::Send { fd, .. } => {
                let png = s.png.clone();
                // an app that reads slowly keeps nobody else waiting
                std::thread::spawn(move || give(fd, &png));
            }
            source::Event::Cancelled => s.gone = true,
            _ => {}
        }
    }
}

fn give(fd: OwnedFd, png: &[u8]) {
    // it may close early: it only wanted to look
    let _ = File::from(fd).write_all(png);
}

impl Dispatch<device::ZwlrDataControlDeviceV1, ()> for Clip {
    fn event(s: &mut Self, _: &device::ZwlrDataControlDeviceV1, e: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            device::Event::DataOffer { id } => id.destroy(),
            device::Event::Finished => s.gone = true,
            _ => {}
        }
    }

    event_created_child!(Clip, device::ZwlrDataControlDeviceV1, [device::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ())]);
}

delegate_noop!(Clip: ignore ZwlrDataControlOfferV1);
delegate_noop!(Clip: ZwlrDataControlManagerV1);
delegate_noop!(Clip: ignore WlSeat);

#[cfg(test)]
mod tests {
    use super::*;

    /// 3 x 2, the pixels numbered 1..6 as they should be seen, as a monitor
    /// with this turn has them in its buffer.
    fn turned(quarters: u8, flipped: bool, width: usize, height: usize, seen: [u8; 6]) -> Frame {
        let data = seen.iter().flat_map(|n| [*n, 0, 9, 0]).collect();
        Frame { width, height, order: Order::Bgrx, turn: Turn { quarters, flipped }, data }
    }

    #[test]
    fn upright() {
        let see = |f: Frame| {
            let f = f.upright();
            (f.width, f.height, f.data.chunks(4).map(|p| p[0]).collect::<Vec<_>>())
        };
        let right = (3, 2, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(see(turned(0, false, 3, 2, [1, 2, 3, 4, 5, 6])), right);
        assert_eq!(see(turned(2, false, 3, 2, [6, 5, 4, 3, 2, 1])), right);
        assert_eq!(see(turned(1, false, 2, 3, [3, 6, 2, 5, 1, 4])), right);
        assert_eq!(see(turned(3, false, 2, 3, [4, 1, 5, 2, 6, 3])), right);
        assert_eq!(see(turned(0, true, 3, 2, [3, 2, 1, 6, 5, 4])), right);
    }

    #[test]
    fn colours() {
        let f = Frame { width: 1, height: 1, order: Order::Rgbx, turn: Turn::default(), data: vec![1, 2, 3, 0] }.upright();
        assert_eq!((f.data, f.order), (vec![3, 2, 1, 255], Order::Bgrx));
    }

    /// Another app that pastes.
    #[derive(Default)]
    struct Paste {
        offer: Option<ZwlrDataControlOfferV1>,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Paste {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<device::ZwlrDataControlDeviceV1, ()> for Paste {
        fn event(s: &mut Self, _: &device::ZwlrDataControlDeviceV1, e: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let device::Event::Selection { id } = e {
                s.offer = id;
            }
        }

        event_created_child!(Paste, device::ZwlrDataControlDeviceV1, [device::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ())]);
    }

    delegate_noop!(Paste: ignore ZwlrDataControlOfferV1);
    delegate_noop!(Paste: ZwlrDataControlManagerV1);
    delegate_noop!(Paste: ignore WlSeat);

    fn paste() -> Vec<u8> {
        let (_c, globals, mut queue) = connect::<Paste>().unwrap();
        let qh = queue.handle();
        let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).unwrap();
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
        let _device = manager.get_data_device(&seat, &qh, ());
        let mut p = Paste::default();
        queue.roundtrip(&mut p).unwrap();
        let Some(offer) = p.offer else { return Vec::new() };
        let (from, to) = rustix::pipe::pipe().unwrap();
        offer.receive("image/png".into(), to.as_fd());
        queue.flush().unwrap();
        drop(to);
        let mut got = Vec::new();
        std::io::Read::read_to_end(&mut File::from(from), &mut got).unwrap();
        got
    }

    /// On a Wayfire of its own, not the desktop: it changes the clipboard.
    #[test]
    #[ignore = "needs a compositor"]
    fn on_a_compositor() {
        let mut c = Camera::new().unwrap();
        let name = c.state.outputs[0].1.clone();
        let f = c.picture(&name, false).unwrap().upright();
        assert_eq!(f.data.len(), f.width * f.height * 4);
        assert!(c.picture("no such monitor", false).is_err());
        // larger than a pipe takes at once, twice, and then something else
        for n in [1u8, 2] {
            let png = vec![n; 300_000];
            copy_png(png.clone());
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(paste(), png);
            assert_eq!(paste(), png);
        }
    }
}
