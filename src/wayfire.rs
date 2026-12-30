//! Wayfire IPC (ipc + ipc-rules plugins): a native-endian u32 length and a
//! JSON body {"method", "data"} over the socket in $WAYFIRE_SOCKET.
//!
//! Calls are made on a short-lived connection from the UI thread (they
//! answer immediately; a timeout keeps a stuck compositor from freezing
//! the shell). Events come in on a second connection read by a background
//! thread and are handed to the main loop.

use crate::framed::{recv, send};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// Longest a call may block the UI thread.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

fn socket() -> Option<UnixStream> {
    UnixStream::connect(std::env::var("WAYFIRE_SOCKET").ok()?).ok()
}

/// Call an IPC method; None when Wayfire is not reachable or does not
/// answer in time.
pub fn call(method: &str, data: Value) -> Option<Value> {
    let mut sock = socket()?;
    sock.set_read_timeout(Some(CALL_TIMEOUT)).ok()?;
    sock.set_write_timeout(Some(CALL_TIMEOUT)).ok()?;
    send(&mut sock, &json!({ "method": method, "data": data })).ok()?;
    let reply: Value = recv(&mut sock).ok()?;
    if reply.get("result").and_then(|r| r.as_str()) == Some("error") {
        eprintln!("splash-shell: wayfire {method}: {reply}");
    }
    Some(reply)
}

// ---- the shell's output ---------------------------------------------------------

thread_local! {
    /// The Wayfire output the top bar and the overview are on.
    static OUTPUT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Make the output called `connector` (a GDK monitor's connector, which
/// is Wayfire's output name) the one workspace and overview calls act on.
/// Unknown: they act on the focused output.
pub fn set_output(connector: Option<&str>) {
    let id = connector.and_then(|name| {
        let Some(Value::Array(outputs)) = call("window-rules/list-outputs", json!({})) else {
            return None;
        };
        outputs.iter().find(|o| o["name"] == name).and_then(|o| o["id"].as_u64())
    });
    if id.is_none() {
        eprintln!("splash-shell: no Wayfire output {connector:?}, using the focused one");
    }
    OUTPUT.with(|o| o.set(id));
}

/// The connector of the primary monitor (splash-displays plugin).
pub fn primary_monitor() -> Option<String> {
    let reply = call("splash-displays/get", json!({}))?;
    reply["primary"].as_str().filter(|p| !p.is_empty()).map(String::from)
}

/// Is Ctrl held (splash-windows plugin)?
pub fn ctrl() -> bool {
    call("splash-windows/ctrl", json!({})).is_some_and(|r| r["ctrl"] == true)
}

pub fn output() -> Option<u64> {
    OUTPUT.with(Cell::get)
}

/// `data` plus "output-id" when the shell's output is known.
fn on_output(mut data: Value) -> Value {
    if let (Some(id), Some(map)) = (output(), data.as_object_mut()) {
        map.insert("output-id".into(), id.into());
    }
    data
}

/// A mapped toplevel window.
#[derive(Clone, Debug)]
pub struct View {
    pub id: u64,
    pub app_id: String,
    pub output_id: Option<u64>,
    /// horizontal centre relative to the current workspace of its output (px)
    pub center_x: f64,
    /// maximized or fullscreen
    pub fills: bool,
    pub minimized: bool,
}

pub fn list_views() -> Vec<View> {
    let Some(Value::Array(views)) = call("window-rules/list-views", json!({})) else {
        return Vec::new();
    };
    views
        .iter()
        .filter(|v| v["role"] == "toplevel" && v["mapped"] == true)
        .filter_map(|v| {
            Some(View {
                id: v["id"].as_u64()?,
                app_id: v["app-id"].as_str().unwrap_or("").to_string(),
                output_id: v["output-id"].as_u64(),
                center_x: v["geometry"]["x"].as_f64().unwrap_or(0.0)
                    + v["geometry"]["width"].as_f64().unwrap_or(0.0) / 2.0,
                fills: (v["fullscreen"] == true || v["tiled-edges"] == 15) && v["minimized"] != true,
                minimized: v["minimized"] == true,
            })
        })
        .collect()
}

pub fn focus_view(id: u64) {
    call("window-rules/focus-view", json!({ "id": id }));
}

pub fn close_view(id: u64) {
    call("window-rules/close-view", json!({ "id": id }));
}

/// The workspace grid of the shell's output (or the focused one).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Workspaces {
    pub output_id: u64,
    pub current: i64,
    pub count: i64,
    pub output_width: f64,
}

pub fn workspaces() -> Option<Workspaces> {
    let out = match output() {
        Some(id) => call("window-rules/output-info", json!({ "id": id }))?,
        None => call("window-rules/get-focused-output", json!({}))?,
    };
    let info = if out["info"].is_object() { &out["info"] } else { &out };
    Some(Workspaces {
        output_id: info["id"].as_u64()?,
        current: info["workspace"]["x"].as_i64().unwrap_or(0),
        count: info["workspace"]["grid_width"].as_i64().unwrap_or(1),
        output_width: info["geometry"]["width"].as_f64().unwrap_or(1.0),
    })
}

pub fn set_workspace(ws: &Workspaces, x: i64) {
    call(
        "vswitch/set-workspace",
        json!({ "x": x, "y": 0, "output-id": ws.output_id }),
    );
}

/// The splash-overview plugin (GNOME-style overview, dynamic workspaces).
pub mod overview {
    use super::*;

    /// Is the plugin loaded? (Without it the shell falls back to scale.)
    pub fn available() -> bool {
        call("splash-overview/info", json!({}))
            .is_some_and(|r| r["result"].as_str() == Some("ok"))
    }

    pub fn open() {
        call("splash-overview/open", on_output(json!({})));
    }

    pub fn close() {
        call("splash-overview/close", on_output(json!({})));
    }

    /// What splash-overview/info reports for the focused output.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Info {
        /// open (and not closing)
        pub active: bool,
        pub current: i64,
        pub count: i64,
    }

    pub fn info() -> Option<Info> {
        let r = call("splash-overview/info", on_output(json!({})))?;
        Some(Info {
            active: r["active"].as_bool()?,
            current: r["current"].as_i64()?,
            count: r["count"].as_i64()?,
        })
    }

    /// The card for a `w` x `h` screen, with and without the workspace
    /// thumbnails (crate::layout, GNOME's numbers).
    pub fn layout_json(w: i32, h: i32) -> Value {
        use crate::layout;
        let mode = |thumbs: bool| {
            let card = layout::card(w, h, thumbs);
            json!({
                "x": card.x.round() as i64, "y": card.y.round() as i64,
                "width": card.w.round() as i64, "height": card.h.round() as i64,
                "gap": layout::card_gap(w, card).round() as i64,
                "radius": layout::card_radius(w, card) as i64,
            })
        };
        let mut data = mode(false);
        let mut thumbs = mode(true);
        thumbs["top"] = layout::thumbnails_top(h).into();
        thumbs["size"] = layout::thumbnails_height(h).into();
        data["thumbnails"] = thumbs;
        data
    }

    pub fn set_layout(w: i32, h: i32) {
        call("splash-overview/set-layout", layout_json(w, h));
    }

    /// The overview's backdrop: the blurred wallpaper (a PNG), tinted.
    /// Wayfire drops a call whose caller stopped waiting, and right after
    /// logging in on a slow computer it is busy for longer than that: then
    /// the overview would stay plain all session, so ask again.
    pub fn set_backdrop(path: &std::path::Path, tint: [f64; 4]) {
        backdrop(path.to_path_buf(), tint, 10);
    }

    fn backdrop(path: std::path::PathBuf, tint: [f64; 4], tries: u32) {
        let data = json!({ "path": path.to_string_lossy(), "tint": tint });
        if call("splash-overview/set-backdrop", data).is_none() && tries > 1 {
            gtk::glib::timeout_add_seconds_local_once(3, move || backdrop(path, tint, tries - 1));
        }
    }
}

/// The splash-windows plugin: the menu of the maximize button.
pub mod windows {
    use super::*;
    use std::net::Shutdown;
    use std::sync::{Arc, Mutex};

    /// Do `action` (see plugin/splash-windows.cpp) with a window.
    pub fn act(id: u64, action: &str, more: Value) {
        let mut data = json!({ "id": id, "action": action });
        if let (Some(d), Value::Object(more)) = (data.as_object_mut(), more) {
            d.extend(more);
        }
        call("splash-windows/do", data);
    }

    /// How the title bars look that the splash-decoration plugin draws.
    pub fn look(look: Value) {
        call("splash-decoration/look", look);
    }

    /// A click on a maximize button is told instead of done, as long as
    /// somebody watches; without it the button maximizes.
    pub const MAXIMIZE: &str = "splash-windows/watch";
    /// Right clicks on windows, and what is done after them.
    pub const RIGHT: &str = "splash-windows/watch-right";

    /// Hears what the plugin tells, as long as this lives.
    pub struct Watch(Arc<Mutex<State>>);

    #[derive(Default)]
    struct State {
        ended: bool,
        sock: Option<UnixStream>,
    }

    impl Watch {
        /// `what`: MAXIMIZE or RIGHT. `heard` runs on the watching thread.
        pub fn new(what: &'static str, heard: impl Fn(Value) + Send + 'static) -> Watch {
            let state = Arc::new(Mutex::new(State::default()));
            let shared = state.clone();
            std::thread::spawn(move || loop {
                if let Some(mut sock) = socket() {
                    {
                        let mut s = shared.lock().unwrap();
                        if s.ended {
                            return;
                        }
                        s.sock = sock.try_clone().ok();
                    }
                    if send(&mut sock, &json!({ "method": what, "data": {} })).is_ok() {
                        while let Ok(event) = recv::<Value>(&mut sock) {
                            // the first is the answer
                            if event["event"].is_string() {
                                heard(event);
                            }
                        }
                    }
                }
                if shared.lock().unwrap().ended {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            });
            Watch(state)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            let mut s = self.0.lock().unwrap();
            s.ended = true;
            if let Some(sock) = s.sock.take() {
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
    }
}

pub fn set_options(options: Value) {
    call("wayfire/set-config-options", options);
}

pub fn toggle_scale() {
    call("scale/toggle", json!({}));
}

type Handler = Box<dyn Fn(Value)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Deliver the given Wayfire events to `handler` on the main loop.
pub fn watch(events: &[&str], handler: impl Fn(Value) + 'static) {
    // one watcher per process: the shell's
    let first = HANDLER.with(|h| h.borrow_mut().replace(Box::new(handler)).is_none());
    assert!(first, "wayfire::watch called twice");
    let events: Vec<String> = events.iter().map(|s| s.to_string()).collect();
    std::thread::spawn(move || loop {
        if let Some(mut sock) = socket() {
            let watch = json!({ "method": "window-rules/events/watch", "data": { "events": events } });
            if send(&mut sock, &watch).is_ok() && recv::<Value>(&mut sock).is_ok() {
                while let Ok(event) = recv::<Value>(&mut sock) {
                    gtk::glib::MainContext::default().invoke(move || {
                        HANDLER.with(|h| {
                            if let Some(h) = h.borrow().as_ref() {
                                h(event);
                            }
                        });
                    });
                }
            }
        }
        // Wayfire not up yet, or the connection dropped: try again.
        std::thread::sleep(std::time::Duration::from_secs(1));
    });
}
