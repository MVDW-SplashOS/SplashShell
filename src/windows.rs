//! The buttons of windows, chosen in Settings › Desktop (declared in
//! data/settings/com.splashos.Shell.json): which there are, and whether the
//! maximize button fills the screen or opens the menu below.
//!
//! The menu: halves, quarters and the like, always on top, on all workspaces,
//! another workspace or monitor. Apps draw their own buttons and only ask to
//! be maximized; the splash-windows plugin tells us instead when that was a
//! click, so this works in every app. Without the plugin, or while this shell
//! does not listen, the button maximizes.

use crate::desktopicons::settings_path;
use crate::system::debounced;
use crate::wayfire::windows::{act, Watch};
use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const LAYOUT: &str = "button-layout";
/// Between the menu and the sides of the screen, and below the pointer.
const MARGIN: i32 = 8;
const BELOW: i32 = 16;

// ---- which buttons ----------------------------------------------------------

#[derive(Debug, PartialEq)]
struct Choice {
    minimize: bool,
    maximize: bool,
    menu: bool,
}

impl Choice {
    /// Out of the file that Settings writes.
    fn read(json: &str) -> Choice {
        let set: Value = serde_json::from_str(json).unwrap_or_default();
        let on = |key: &str| set[key].as_bool().unwrap_or(true);
        Choice { minimize: on("window-minimize"), maximize: on("window-maximize"), menu: set["window-maximize-click"] != "fill" }
    }

    /// `old` (GNOME's button-layout, "left:right") with these buttons, on the
    /// side where the close button is.
    fn layout(&self, old: &str) -> String {
        let (left, right) = old.split_once(':').unwrap_or((old, ""));
        let others = |side: &str| -> Vec<String> { side.split(',').map(str::trim).filter(|b| !["", "minimize", "maximize"].contains(b)).map(String::from).collect() };
        let (mut left, mut right) = (others(left), others(right));
        let ours = [("minimize", self.minimize), ("maximize", self.maximize)].into_iter().filter(|b| b.1).map(|b| b.0.to_string());
        if let Some(i) = left.iter().position(|b| b == "close") {
            left.splice(i + 1..i + 1, ours);
        } else {
            let i = right.iter().position(|b| b == "close").unwrap_or(right.len());
            right.splice(i..i, ours);
        }
        format!("{}:{}", left.join(","), right.join(","))
    }
}

thread_local! {
    static MENU: RefCell<Option<Rc<Menu>>> = const { RefCell::new(None) };
}

/// Applies the choice now, and when it changes.
pub fn follow() {
    let watch: RefCell<Option<Watch>> = RefCell::default();
    let apply = move || {
        let choice = Choice::read(&std::fs::read_to_string(settings_path()).unwrap_or_default());
        if let Some(schema) = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(SCHEMA, true)) {
            let settings = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
            let (old, new) = (settings.string(LAYOUT), choice.layout(&settings.string(LAYOUT)));
            if old != new {
                if let Err(e) = settings.set_string(LAYOUT, &new) {
                    eprintln!("splash-shell: cannot change the window buttons: {e}");
                }
            }
        }
        let on = watch.borrow().is_some();
        if choice.menu != on {
            watch.replace(choice.menu.then(|| Watch::new(|event| glib::MainContext::default().invoke(move || open(event)))));
        }
    };
    apply();
    let file = gio::File::for_path(settings_path());
    if let Ok(m) = file.monitor(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
        let changed = debounced(200, apply);
        m.connect_changed(move |_, _, _, _| changed());
        // followed for as long as the shell runs
        std::mem::forget(m);
    }
}

// ---- the menu -----------------------------------------------------------------

/// What the plugin says about the window.
#[derive(Clone, Debug, Deserialize)]
struct Asked {
    id: u64,
    output: String,
    x: i32,
    y: i32,
    /// as the numbers on a keyboard; 0: not tiled
    slot: u32,
    above: bool,
    sticky: bool,
    workspace: i64,
    workspaces: i64,
    #[serde(default)]
    outputs: Vec<String>,
}

/// The slots, their names, and what they fill of the screen (x, y, w, h).
type Tile = (u32, &'static str, (f64, f64, f64, f64));
const CENTER: u32 = 100;
const TILES: [Tile; 10] = [
    (5, "Fill the Screen", (0.0, 0.0, 1.0, 1.0)),
    (4, "Left Half", (0.0, 0.0, 0.5, 1.0)),
    (6, "Right Half", (0.5, 0.0, 0.5, 1.0)),
    (8, "Top Half", (0.0, 0.0, 1.0, 0.5)),
    (2, "Bottom Half", (0.0, 0.5, 1.0, 0.5)),
    (CENTER, "Center", (0.2, 0.2, 0.6, 0.6)),
    (7, "Top Left", (0.0, 0.0, 0.5, 0.5)),
    (9, "Top Right", (0.5, 0.0, 0.5, 0.5)),
    (1, "Bottom Left", (0.0, 0.5, 0.5, 0.5)),
    (3, "Bottom Right", (0.5, 0.5, 0.5, 0.5)),
];

/// Where a menu `size` long starts, wanted at `at`, on a screen `room` long.
fn within(at: i32, size: i32, room: i32) -> i32 {
    at.min(room - size - MARGIN).max(MARGIN)
}

struct Menu {
    window: gtk::Window,
    id: u64,
}

pub fn on_event(event: &Value) {
    if event["event"] == "view-unmapped" {
        let gone = MENU.with(|m| m.borrow().as_ref().is_some_and(|m| event["view"]["id"] == m.id));
        if gone {
            close();
        }
    }
}

fn close() {
    if let Some(m) = MENU.with(|m| m.borrow_mut().take()) {
        m.window.destroy();
    }
}

fn open(event: Value) {
    let asked: Asked = match serde_json::from_value(event) {
        Ok(a) => a,
        Err(e) => return eprintln!("splash-shell: the menu of a window: {e}"),
    };
    close();
    let monitors = gdk::Display::default().map(|d| d.monitors());
    let monitor = monitors.and_then(|m| m.iter::<gdk::Monitor>().filter_map(Result::ok).find(|m| m.connector().as_deref() == Some(asked.output.as_str())));

    // over the whole monitor: a click beside the menu closes it
    let window = gtk::Window::builder().css_classes(["window-menu-window"]).build();
    window.init_layer_shell();
    window.set_namespace(Some("splash-window-menu"));
    window.set_layer(Layer::Overlay);
    window.set_monitor(monitor.as_ref());
    window.set_keyboard_mode(KeyboardMode::Exclusive);
    window.set_exclusive_zone(-1);
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    let menu = content(&asked);
    menu.set_halign(gtk::Align::Start);
    menu.set_valign(gtk::Align::Start);
    let around = gtk::Box::new(gtk::Orientation::Vertical, 0);
    around.append(&menu);
    window.set_child(Some(&around));
    let (width, height) = (menu.measure(gtk::Orientation::Horizontal, -1).1, menu.measure(gtk::Orientation::Vertical, -1).1);
    let room = monitor.map(|m| m.geometry()).map_or((i32::MAX, i32::MAX), |g| (g.width(), g.height()));
    menu.set_margin_start(within(asked.x - width / 2, width, room.0));
    menu.set_margin_top(within(asked.y + BELOW, height, room.1));

    let beside = gtk::GestureClick::builder().button(0).build();
    let inside = menu.downgrade();
    beside.connect_pressed(move |g, _, x, y| {
        let on_menu = inside.upgrade().zip(g.widget()).and_then(|(m, w)| m.compute_bounds(&w)).is_some_and(|b| b.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)));
        if !on_menu {
            close();
        }
    });
    window.add_controller(beside);
    // when it is let go: see topbar::close_on_escape_release
    let keys = gtk::EventControllerKey::new();
    let pressed = Rc::new(Cell::new(false));
    let p = pressed.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            p.set(true);
        }
        glib::Propagation::Proceed
    });
    keys.connect_key_released(move |_, key, _, _| {
        if key == gdk::Key::Escape && pressed.get() {
            close();
        }
    });
    window.add_controller(keys);
    window.present();
    MENU.with(|m| m.replace(Some(Rc::new(Menu { window, id: asked.id }))));
}

fn content(asked: &Asked) -> gtk::Box {
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu.add_css_class("frosted-glass");
    menu.add_css_class("window-menu");
    let id = asked.id;

    let tiles = gtk::Grid::builder().column_spacing(2).row_spacing(2).halign(gtk::Align::Center).build();
    for (i, (slot, name, part)) in TILES.iter().enumerate() {
        let (slot, current) = (*slot, *slot == asked.slot);
        let button = gtk::Button::builder().child(&picture(*part)).css_classes(["tile"]).build();
        let name = if current { "Restore Size" } else { *name };
        button.set_tooltip_text(Some(name));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        if current {
            button.add_css_class("current");
        }
        button.connect_clicked(move |_| {
            close();
            match slot {
                CENTER => act(id, "center", json!({})),
                _ => act(id, "slot", json!({ "slot": if current { 0 } else { slot } })),
            }
        });
        tiles.attach(&button, i as i32 % 5, i as i32 / 5, 1, 1);
    }
    menu.append(&tiles);
    menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let row = |name: &str, end: Option<&gtk::Widget>| {
        let inside = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        inside.append(&gtk::Label::builder().label(name).xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(28).build());
        if let Some(end) = end {
            inside.append(end);
        }
        let button = gtk::Button::builder().child(&inside).css_classes(["row"]).build();
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        menu.append(&button);
        button
    };
    let does = |name: &str, keys: &str, action: &'static str, more: Value| {
        let keys = gtk::Label::builder().label(keys).css_classes(["keys"]).build();
        row(name, Some(keys.upcast_ref())).connect_clicked(move |_| {
            close();
            act(id, action, more.clone());
        });
    };
    let toggle = |name: &str, on: bool, action: &'static str| {
        let switch = gtk::Switch::builder().active(on).can_target(false).focusable(false).valign(gtk::Align::Center).build();
        // it stays open: the switch shows what happened
        row(name, Some(switch.upcast_ref())).connect_clicked(move |_| {
            switch.set_active(!switch.is_active());
            act(id, action, json!({}));
        });
    };
    does("Full Screen", "Super+F11", "fullscreen", json!({}));
    if asked.slot != 0 {
        does("Restore Size", "Super+Down", "slot", json!({ "slot": 0 }));
    }
    menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    toggle("Always on Top", asked.above, "above");
    toggle("On All Workspaces", asked.sticky, "sticky");

    let (left, right) = (!asked.sticky && asked.workspace > 0, !asked.sticky && asked.workspace + 1 < asked.workspaces);
    let elsewhere: Vec<&String> = asked.outputs.iter().filter(|o| **o != asked.output).collect();
    if left || right || !elsewhere.is_empty() {
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    }
    if left {
        does("Move to Left Workspace", "", "workspace", json!({ "by": -1 }));
    }
    if right {
        does("Move to Right Workspace", "", "workspace", json!({ "by": 1 }));
    }
    for output in elsewhere {
        does(&format!("Move to {}", monitor_name(output)), "", "output", json!({ "name": output }));
    }
    menu
}

/// The monitor's name for people.
fn monitor_name(connector: &str) -> String {
    let monitors = gdk::Display::default().map(|d| d.monitors());
    let monitor = monitors.and_then(|m| m.iter::<gdk::Monitor>().filter_map(Result::ok).find(|m| m.connector().as_deref() == Some(connector)));
    let model = monitor.and_then(|m| m.model()).filter(|m| !m.trim().is_empty());
    model.map_or_else(|| connector.to_string(), |m| format!("{m} ({connector})"))
}

/// A screen with a part of it filled.
fn picture((x, y, w, h): (f64, f64, f64, f64)) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().content_width(28).content_height(20).can_target(false).build();
    area.set_draw_func(move |area, cr, width, height| {
        let c = area.color();
        let (width, height) = (width as f64, height as f64);
        cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
        cr.set_line_width(1.5);
        rounded(cr, 0.75, 0.75, width - 1.5, height - 1.5, 4.0);
        let _ = cr.stroke();
        // a gap to the frame, and between the halves
        let (iw, ih, gap) = (width - 5.0, height - 5.0, 0.75);
        rounded(cr, 2.5 + x * iw + gap, 2.5 + y * ih + gap, w * iw - 2.0 * gap, h * ih - 2.0 * gap, 1.5);
        let _ = cr.fill();
    });
    area
}

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::FRAC_PI_2;
    cr.new_sub_path();
    for (i, (cx, cy)) in [(x + w - r, y + r), (x + w - r, y + h - r), (x + r, y + h - r), (x + r, y + r)].into_iter().enumerate() {
        let from = (i as f64 - 1.0) * FRAC_PI_2;
        cr.arc(cx, cy, r, from, from + FRAC_PI_2);
    }
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons() {
        let all = Choice::read("");
        assert_eq!(all, Choice { minimize: true, maximize: true, menu: true });
        assert_eq!(all.layout("appmenu:close"), "appmenu:minimize,maximize,close");
        // again: the same
        assert_eq!(all.layout("appmenu:minimize,maximize,close"), "appmenu:minimize,maximize,close");
        // on the left the close button stays outside
        assert_eq!(all.layout("close:appmenu"), "close,minimize,maximize:appmenu");
        assert_eq!(all.layout(""), ":minimize,maximize");
        let one = Choice::read(r#"{"window-maximize": false, "window-maximize-click": "fill"}"#);
        assert_eq!((one.layout("appmenu:minimize,maximize,close").as_str(), one.menu), ("appmenu:minimize,close", false));
    }

    /// What Settings shows until something is chosen is what we do.
    #[test]
    fn same_defaults() {
        let declared: Value = serde_json::from_str(include_str!("../data/settings/com.splashos.Shell.json")).unwrap();
        let all = declared["groups"].as_array().unwrap().iter().flat_map(|g| g["settings"].as_array().unwrap());
        let defaults: serde_json::Map<String, Value> = all.map(|s| (s["key"].as_str().unwrap().into(), s["default"].clone())).collect();
        assert!(["window-minimize", "window-maximize", "window-maximize-click"].iter().all(|k| defaults.contains_key(*k)));
        assert_eq!(Choice::read(&Value::Object(defaults).to_string()), Choice::read("{}"));
    }

    #[test]
    fn on_the_screen() {
        assert_eq!(within(500, 200, 1280), 500);
        assert_eq!(within(1200, 200, 1280), 1072);
        assert_eq!(within(-40, 200, 1280), MARGIN);
        // no room at all: its beginning
        assert_eq!(within(50, 900, 600), MARGIN);
    }
}
