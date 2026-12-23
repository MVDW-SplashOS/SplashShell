//! Icons on the desktop: This PC, folders of the user, drives and the trash,
//! on the primary monitor from the top right down (the widgets start at the
//! left) or where they were dragged to, which is kept in
//! ~/.config/splash-shell/desktop-icons, one per line: `<column> <row>
//! <which>` (desk.rs). They make way for widgets. Off until switched on in Settings › Desktop, which
//! data/settings/com.splashos.Shell.json declares; Settings writes what was
//! changed to a file that is read here, and followed.
//!
//! A double click opens one in the file manager. Drives (all that Files has
//! in its sidebar) are mounted first when they are not yet; their menu
//! unmounts them. The background has no keyboard, so neither have these.

use crate::apps;
use crate::desk::{self, Area, Corner, Grid, Slot};
use crate::layout::BAR_HEIGHT;
use crate::system::{debounced, run, run_status};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use serde::Deserialize;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const DECLARED: &str = include_str!("../data/settings/com.splashos.Shell.json");
/// Room for one icon, and between the icons and the side of the screen.
const WIDTH: i32 = 112;
const HEIGHT: i32 = 112;
const MARGIN: i32 = 16;
const GAP: i32 = 8;
const SIZE: (i32, i32) = (WIDTH - GAP, HEIGHT - GAP);
/// A press that moves further than this is a drag.
const DRAG: f64 = 8.0;

// ---- settings -------------------------------------------------------------

pub fn settings_path() -> PathBuf {
    apps::user_config().join(format!("splashos/settings/{}.json", crate::APP_ID))
}

/// The desktop's switches that are on.
fn switched_on(file: &Path) -> Vec<String> {
    let json = |s: &str| serde_json::from_str::<Value>(s).unwrap_or_default();
    let set = json(&std::fs::read_to_string(file).unwrap_or_default());
    let declared = json(DECLARED);
    let all = declared["groups"].as_array().into_iter().flatten().flat_map(|g| g["settings"].as_array().into_iter().flatten());
    let on = |s: &&Value| s["key"].as_str().and_then(|k| set[k].as_bool()).or(s["default"].as_bool()) == Some(true);
    all.filter(on).filter_map(|s| s["key"].as_str().filter(|k| k.starts_with("desktop-")).map(String::from)).collect()
}

// ---- what there is ----------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Drive {
    device: String,
    name: String,
    mount: Option<PathBuf>,
    /// can be unplugged
    removable: bool,
}

#[derive(Deserialize)]
struct Answer {
    blockdevices: Vec<Device>,
}

#[derive(Deserialize)]
struct Device {
    path: String,
    label: Option<String>,
    fstype: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    hotplug: bool,
    size: Option<u64>,
    parttypename: Option<String>,
    #[serde(default)]
    children: Vec<Device>,
}

const LSBLK: [&str; 6] = ["lsblk", "--json", "--bytes", "--tree", "--output", "PATH,LABEL,FSTYPE,MOUNTPOINTS,HOTPLUG,SIZE,PARTTYPENAME"];

/// Drives for people out of lsblk's answer, not the system's own: the same
/// as in the sidebar of Files (its src/places.rs).
fn drives(json: &str) -> Vec<Drive> {
    let mut out = Vec::new();
    if let Ok(a) = serde_json::from_str::<Answer>(json) {
        collect(a.blockdevices, false, &mut out);
    }
    out
}

fn collect(devices: Vec<Device>, hotplug: bool, out: &mut Vec<Drive>) {
    for d in devices {
        let hotplug = hotplug || d.hotplug;
        out.extend(drive(&d, hotplug));
        collect(d.children, hotplug, out);
    }
}

fn drive(d: &Device, hotplug: bool) -> Option<Drive> {
    let fs = d.fstype.as_deref().unwrap_or("");
    // swap, RAID members and the like have no files
    if fs.is_empty() || fs == "swap" || fs.contains("_member") || fs.contains("LUKS") || (fs == "squashfs" && !hotplug) {
        return None;
    }
    let mounts: Vec<&str> = d.mountpoints.iter().flatten().map(String::as_str).collect();
    let mount = mounts.iter().find(|m| ["/run/media/", "/media/", "/mnt/"].iter().any(|p| m.starts_with(p))).map(PathBuf::from);
    if mount.is_none() && !mounts.is_empty() {
        // the system's
        return None;
    }
    // what is not mounted and cannot be unplugged: only another system's
    // data, not boot partitions or a second SplashOS
    let kind = d.parttypename.as_deref().unwrap_or("");
    let data = ["ntfs", "exfat", "vfat", "hfsplus", "apfs"].contains(&fs) && !kind.contains("EFI") && !kind.contains("recovery");
    if mount.is_none() && !hotplug && !data {
        return None;
    }
    let name = d.label.clone().filter(|l| !l.trim().is_empty()).unwrap_or_else(|| format!("{} Drive", glib::format_size(d.size.unwrap_or(0))));
    Some(Drive { device: d.path.clone(), name, mount, removable: hotplug })
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Uri(String),
    Drive(Drive),
}

#[derive(Clone, Debug, PartialEq)]
struct Icon {
    name: String,
    icon: &'static str,
    target: Target,
}

type Place = (&'static str, &'static str, glib::UserDirectory, &'static str);

const FOLDERS: [Place; 5] = [
    ("desktop-documents", "Documents", glib::UserDirectory::Documents, "folder-documents"),
    ("desktop-downloads", "Downloads", glib::UserDirectory::Downloads, "folder-download"),
    ("desktop-music", "Music", glib::UserDirectory::Music, "folder-music"),
    ("desktop-pictures", "Pictures", glib::UserDirectory::Pictures, "folder-pictures"),
    ("desktop-videos", "Videos", glib::UserDirectory::Videos, "folder-videos"),
];

fn uri(path: &Path) -> Target {
    Target::Uri(gio::File::for_path(path).uri().into())
}

/// The icons for these switches. `dir` is where a folder of the user is.
fn icons(on: &[String], home: &Path, dir: impl Fn(glib::UserDirectory) -> Option<PathBuf>, drives: &[Drive], trash_full: bool) -> Vec<Icon> {
    let on = |key: &str| on.iter().any(|k| k == key);
    if !on("desktop-icons") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut add = |name: &str, icon, target| out.push(Icon { name: name.into(), icon, target });
    if on("desktop-this-pc") {
        add("This PC", "computer", uri(Path::new("/")));
    }
    if on("desktop-home") {
        add("Home", "user-home", uri(home));
    }
    for (key, name, which, icon) in FOLDERS {
        // one that is not set up is the home folder itself
        let path = dir(which).filter(|p| p != home).unwrap_or_else(|| home.join(name));
        if on(key) && path.is_dir() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.into());
            add(&name, icon, uri(&path));
        }
    }
    for d in drives.iter().filter(|_| on("desktop-drives")) {
        add(&d.name, if d.removable { "drive-removable-media" } else { "drive-harddisk" }, Target::Drive(d.clone()));
    }
    if on("desktop-trash") {
        add("Trash", if trash_full { "user-trash-full" } else { "user-trash" }, Target::Uri("trash:///".into()));
    }
    out
}

// ---- where they are -----------------------------------------------------------

type Kept = Vec<(String, Slot)>;

fn grid(screen: (i32, i32)) -> Grid {
    Grid::new(screen, BAR_HEIGHT, MARGIN, WIDTH - GAP, GAP)
}

fn places_path() -> PathBuf {
    apps::user_config().join("splash-shell/desktop-icons")
}

fn parse(text: &str) -> Kept {
    let line = |l: &str| {
        let mut w = l.splitn(3, ' ');
        let slot = desk::parse(w.next()?, w.next()?)?;
        Some((w.next()?.to_string(), slot))
    };
    text.lines().filter_map(line).collect()
}

fn write(kept: &Kept) -> String {
    kept.iter().map(|(key, slot)| format!("{} {} {key}\n", slot.col, slot.row)).collect()
}

/// What each is called in the file. A drive has another device each time.
fn keys(icons: &[Icon]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for icon in icons {
        let key = match &icon.target {
            Target::Uri(uri) => uri.clone(),
            Target::Drive(d) => format!("drive:{}", d.name.replace(char::is_control, " ")),
        };
        let same = (2..).map(|n| format!("{key}#{n}"));
        let key = std::iter::once(key.clone()).chain(same).find(|k| !out.contains(k)).expect("a free name");
        out.push(key);
    }
    out
}

/// A place for each: where it was put, near it when a widget is there now,
/// or else the first that is free from the top right down. None when the
/// screen is full.
fn arrange(keys: &[String], kept: &Kept, grid: &Grid, widgets: &[Area]) -> Vec<Option<Slot>> {
    let mut out = vec![None; keys.len()];
    let mut taken = widgets.to_vec();
    let wanted: Vec<Option<Slot>> = keys.iter().map(|k| kept.iter().find(|(key, _)| key == k).map(|(_, slot)| *slot)).collect();
    for (out, slot) in out.iter_mut().zip(&wanted) {
        let Some((slot, area)) = slot.map(|s| (s, grid.place(s, SIZE))).filter(|(_, a)| grid.fits(a, &taken)) else { continue };
        *out = Some(slot);
        taken.push(area);
    }
    for (i, slot) in wanted.iter().enumerate().filter(|(_, s)| s.is_some()).chain(wanted.iter().enumerate().filter(|(_, s)| s.is_none())) {
        if out[i].is_some() {
            continue;
        }
        let find = |taken: &[Area]| match slot.map(|s| grid.place(s, SIZE)) {
            Some(a) => grid.nearest(SIZE, (a.x as f64, a.y as f64), taken),
            None => grid.free(SIZE, Corner::TopRight, taken),
        };
        // better over a widget than not at all
        out[i] = find(&taken).or_else(|| find(&taken[widgets.len()..]));
        taken.extend(out[i].map(|s| grid.place(s, SIZE)));
    }
    out
}

fn trash() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(glib::user_data_dir);
    data.join("Trash/files")
}

// ---- on the screen ------------------------------------------------------------

struct Shown {
    icon: Icon,
    key: String,
    slot: Slot,
    tile: gtk::Box,
}

pub struct DesktopIcons {
    over: RefCell<Option<gtk::Overlay>>,
    screen: Cell<(i32, i32)>,
    /// where the widgets are
    widgets: RefCell<Vec<Area>>,
    /// where the user put them, also those that are not there now
    kept: RefCell<Kept>,
    on: RefCell<Vec<String>>,
    drives: RefCell<Vec<Drive>>,
    shown: RefCell<Vec<Shown>>,
    menu: RefCell<Option<gtk::PopoverMenu>>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    /// follows UDisks once drives are to be shown
    following: Cell<bool>,
    /// for that: it closes when nobody has it
    bus: RefCell<Option<gio::DBusConnection>>,
    opacity: Cell<f64>,
}

impl DesktopIcons {
    pub fn new() -> Rc<DesktopIcons> {
        let this = Rc::new(DesktopIcons {
            over: RefCell::default(),
            screen: Cell::new((0, 0)),
            widgets: RefCell::default(),
            kept: RefCell::new(parse(&std::fs::read_to_string(places_path()).unwrap_or_default())),
            on: RefCell::default(),
            drives: RefCell::default(),
            shown: RefCell::default(),
            menu: RefCell::default(),
            monitors: RefCell::default(),
            following: Cell::new(false),
            bus: RefCell::default(),
            opacity: Cell::new(1.0),
        });
        let weak = Rc::downgrade(&this);
        this.watch(&settings_path(), move || {
            let Some(this) = weak.upgrade() else { return };
            this.read_settings();
        });
        let weak = Rc::downgrade(&this);
        this.watch(&trash(), move || {
            let Some(this) = weak.upgrade() else { return };
            this.show();
        });
        this.read_settings();
        this
    }

    /// Calls `f` when this file, or something in this folder, changes. It
    /// need not exist yet.
    fn watch(&self, path: &Path, f: impl Fn() + 'static) {
        let f = debounced(200, f);
        let monitor = gio::File::for_path(path).monitor(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
        self.monitors.borrow_mut().extend(monitor.ok().inspect(|m| {
            m.connect_changed(move |_, _, _, _| f());
        }));
    }

    fn read_settings(self: &Rc<Self>) {
        self.on.replace(switched_on(&settings_path()));
        let on = |k: &str| self.on.borrow().iter().any(|o| o == k);
        if on("desktop-icons") && on("desktop-drives") {
            self.follow_drives();
            self.find_drives(|_| ());
        }
        self.show();
    }

    /// Put them over this wallpaper of a primary monitor of this size.
    pub fn attach(self: &Rc<Self>, over: &gtk::Overlay, width: i32, height: i32) {
        let same = self.over.borrow().as_ref() == Some(over) && self.screen.get() == (width, height);
        if !same {
            self.clear();
            self.over.replace(Some(over.clone()));
            self.screen.set((width, height));
            self.show();
        }
    }

    /// The widgets are here now.
    pub fn set_widgets(self: &Rc<Self>, areas: Vec<Area>) {
        if *self.widgets.borrow() != areas {
            self.widgets.replace(areas);
            self.show();
        }
    }

    /// For the overview without the plugin, which is drawn by the background.
    pub fn set_opacity(&self, opacity: f64) {
        self.opacity.set(opacity);
        for s in self.shown.borrow().iter() {
            s.tile.set_opacity(opacity);
            s.tile.set_can_target(opacity == 1.0);
        }
    }

    // ---- drives -------------------------------------------------------------------

    fn find_drives(self: &Rc<Self>, then: impl FnOnce(&Rc<Self>) + 'static) {
        let this = self.clone();
        run(&LSBLK, move |out| {
            this.drives.replace(drives(&out.unwrap_or_default()));
            this.show();
            then(&this);
        });
    }

    /// Everything UDisks says about drives coming, going and being mounted.
    fn follow_drives(self: &Rc<Self>) {
        if self.following.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        let changed = debounced(300, move || {
            let Some(this) = weak.upgrade() else { return };
            this.find_drives(|_| ());
        });
        let weak = Rc::downgrade(self);
        gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |bus| {
            const UDISKS: &str = "org.freedesktop.UDisks2";
            let bus = match bus {
                Ok(bus) => bus,
                Err(e) => return eprintln!("splash-shell: no news of drives: {e}"),
            };
            bus.signal_subscribe(Some(UDISKS), None, None, None, None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, _| changed());
            // it starts when it is asked something
            bus.call(Some(UDISKS), "/org/freedesktop/UDisks2", "org.freedesktop.DBus.Peer", "Ping", None, None, gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, |_| ());
            let Some(this) = weak.upgrade() else { return };
            this.bus.replace(Some(bus));
        });
    }

    fn mount(self: &Rc<Self>, drive: &Drive) {
        let (this, d) = (self.clone(), drive.clone());
        run_status(&["udisksctl", "mount", "--block-device", &drive.device], move |ok, error| {
            if !ok {
                return tell("The Drive Cannot Be Opened", &d.name, &error);
            }
            this.find_drives(move |this| {
                let mount = this.drives.borrow().iter().find(|x| x.device == d.device).and_then(|x| x.mount.clone());
                mount.into_iter().for_each(|m| open(&gio::File::for_path(m).uri()));
            });
        });
    }

    fn unmount(self: &Rc<Self>, drive: &Drive) {
        let (this, name) = (self.clone(), drive.name.clone());
        run_status(&["udisksctl", "unmount", "--block-device", &drive.device], move |ok, error| {
            if ok {
                this.find_drives(|_| ());
            } else {
                tell("The Drive Is Still in Use", &name, &error);
            }
        });
    }

    // ---- drawing --------------------------------------------------------------------

    fn clear(&self) {
        self.close_menu();
        let Some(over) = self.over.borrow().clone() else { return };
        for s in self.shown.take() {
            over.remove_overlay(&s.tile);
        }
    }

    fn show(self: &Rc<Self>) {
        let Some(over) = self.over.borrow().clone() else { return };
        let full = std::fs::read_dir(trash()).is_ok_and(|mut d| d.next().is_some());
        let wanted = icons(&self.on.borrow(), &glib::home_dir(), glib::user_special_dir, &self.drives.borrow(), full);
        let (grid, keys) = (grid(self.screen.get()), keys(&wanted));
        let slots = arrange(&keys, &self.kept.borrow(), &grid, &self.widgets.borrow());
        let wanted: Vec<_> = wanted.into_iter().zip(keys).zip(slots).filter_map(|((icon, key), slot)| Some((icon, key, slot?))).collect();
        if self.shown.borrow().iter().map(|s| (&s.icon, s.slot)).eq(wanted.iter().map(|(icon, _, slot)| (icon, *slot))) {
            return;
        }
        self.clear();
        let mut shown = Vec::new();
        for (icon, key, slot) in wanted {
            let tile = self.tile(&icon);
            put(&tile, grid.place(slot, SIZE));
            over.add_overlay(&tile);
            shown.push(Shown { icon, key, slot, tile });
        }
        self.shown.replace(shown);
        self.set_opacity(self.opacity.get());
    }

    fn tile(self: &Rc<Self>, icon: &Icon) -> gtk::Box {
        let image = gtk::Image::builder().icon_name(icon.icon).pixel_size(64).build();
        let label = gtk::Label::builder().label(&icon.name).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(12).build();
        let tile = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .width_request(SIZE.0)
            .height_request(SIZE.1)
            .css_classes(["desktop-icon"])
            .build();
        tile.append(&image);
        tile.append(&label);
        let click = gtk::GestureClick::new();
        let (weak, i) = (Rc::downgrade(self), icon.clone());
        click.connect_released(move |_, presses, _, _| {
            let Some(this) = weak.upgrade().filter(|_| presses == 2) else { return };
            this.open(&i);
        });
        tile.add_controller(click);
        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (weak, i) = (Rc::downgrade(self), icon.clone());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let (Some(this), Some(tile)) = (weak.upgrade(), g.widget()) else { return };
            this.open_menu(&tile, &i);
        });
        tile.add_controller(right);
        self.follow_drag(&tile);
        tile
    }

    /// Drag it to another place; an outline shows where it goes.
    fn follow_drag(self: &Rc<Self>, tile: &gtk::Box) {
        let drag = gtk::GestureDrag::new();
        let target: Rc<RefCell<Option<(gtk::Box, Slot)>>> = Rc::default();
        // the tile moves, and what the gesture says is seen from it
        let pointer = |tile: &gtk::Widget, x: f64, y: f64| {
            let p = tile.compute_point(&tile.parent()?, &gtk::graphene::Point::new(x as f32, y as f32))?;
            Some((p.x() as f64, p.y() as f64))
        };
        // where the pointer has it, from its corner
        let grip = Rc::new(Cell::new((0.0, 0.0)));
        let g = grip.clone();
        drag.connect_drag_begin(move |gesture, x, y| {
            let Some(tile) = gesture.widget() else { return };
            let Some((x, y)) = pointer(&tile, x, y) else { return };
            g.set((x - tile.margin_start() as f64, y - tile.margin_top() as f64));
        });
        let (weak, t) = (Rc::downgrade(self), target.clone());
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(this), Some(tile), Some((x, y))) = (weak.upgrade(), g.widget(), g.start_point()) else { return };
            if t.borrow().is_none() && dx.hypot(dy) <= DRAG {
                return;
            }
            let Some(over) = this.over.borrow().clone() else { return };
            let (Some((px, py)), (gx, gy)) = (pointer(&tile, x + dx, y + dy), grip.get()) else { return };
            this.drag_to(&over, &tile, &mut t.borrow_mut(), (px - gx, py - gy));
            // no longer a press
            g.set_state(gtk::EventSequenceState::Claimed);
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |g, _, _| {
            let (Some(this), Some(tile), Some((outline, slot))) = (weak.upgrade(), g.widget(), target.take()) else { return };
            if let Some(over) = outline.parent().and_downcast::<gtk::Overlay>() {
                over.remove_overlay(&outline);
            }
            this.drop_at(&tile, slot);
        });
        tile.add_controller(drag);
    }

    fn drag_to(&self, over: &gtk::Overlay, tile: &gtk::Widget, target: &mut Option<(gtk::Box, Slot)>, (x, y): (f64, f64)) {
        let (grid, (w, h)) = (grid(self.screen.get()), self.screen.get());
        let mut taken = self.widgets.borrow().clone();
        taken.extend(self.shown.borrow().iter().filter(|s| s.tile != *tile).map(|s| grid.place(s.slot, SIZE)));
        let Some(slot) = grid.nearest(SIZE, (x, y), &taken) else { return };
        let (outline, at) = target.get_or_insert_with(|| {
            self.close_menu();
            let outline = desk::outline(true);
            over.add_overlay(&outline);
            // above all the others
            tile.insert_before(over, None::<&gtk::Widget>);
            tile.add_css_class("held");
            (outline, slot)
        });
        *at = slot;
        put(outline, grid.place(slot, SIZE));
        put(tile, Area { x: (x as i32).clamp(0, (w - SIZE.0).max(0)), y: (y as i32).clamp(0, (h - SIZE.1).max(0)), w: SIZE.0, h: SIZE.1 });
    }

    fn drop_at(self: &Rc<Self>, tile: &gtk::Widget, slot: Slot) {
        {
            let mut shown = self.shown.borrow_mut();
            // they can have been built again in the meantime
            let Some(held) = shown.iter().position(|s| s.tile == *tile) else { return };
            let mut kept = self.kept.borrow_mut();
            // the others stay where they are too, instead of moving up
            for (i, s) in shown.iter().enumerate() {
                match kept.iter_mut().find(|(key, _)| *key == s.key) {
                    Some(k) if i == held => k.1 = slot,
                    Some(_) => (),
                    None => kept.push((s.key.clone(), if i == held { slot } else { s.slot })),
                }
            }
            crate::widgets::save(&places_path(), &write(&kept));
            shown[held].slot = slot;
        }
        tile.remove_css_class("held");
        put(tile, grid(self.screen.get()).place(slot, SIZE));
        self.show();
    }

    fn open(self: &Rc<Self>, icon: &Icon) {
        match &icon.target {
            Target::Uri(uri) => open(uri),
            Target::Drive(d) => match &d.mount {
                Some(mount) => open(&gio::File::for_path(mount).uri()),
                None => self.mount(d),
            },
        }
    }

    fn open_menu(self: &Rc<Self>, tile: &gtk::Widget, icon: &Icon) {
        let (actions, menu) = (gio::SimpleActionGroup::new(), gio::Menu::new());
        let add = |name: &str, label: &str, f: Box<dyn Fn()>| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| f());
            actions.add_action(&action);
            menu.append(Some(label), Some(&format!("icon.{name}")));
        };
        let (this, i) = (self.clone(), icon.clone());
        add("open", "Open", Box::new(move || this.open(&i)));
        if let Target::Drive(d @ Drive { mount: Some(_), .. }) = &icon.target {
            let (this, d) = (self.clone(), d.clone());
            add("unmount", "Unmount", Box::new(move || this.unmount(&d)));
        }
        add("settings", "Desktop Settings…", Box::new(settings));
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.insert_action_group("icon", Some(&actions));
        popover.add_css_class("dash-menu");
        self.close_menu();
        popover.set_parent(tile);
        // after its action ran, hence the idle
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |p| {
            let (p, weak) = (p.clone(), weak.clone());
            glib::idle_add_local_once(move || {
                let Some(this) = weak.upgrade().filter(|this| this.menu.borrow().as_ref() == Some(&p)) else { return };
                this.close_menu();
            });
        });
        self.menu.replace(Some(popover.clone()));
        popover.popup();
    }

    /// It has to leave its icon before that goes.
    fn close_menu(&self) {
        if let Some(menu) = self.menu.take() {
            menu.popdown();
            menu.unparent();
        }
    }
}

/// At a place in the overlay it is in.
fn put(w: &impl IsA<gtk::Widget>, a: Area) {
    w.set_halign(gtk::Align::Start);
    w.set_valign(gtk::Align::Start);
    w.set_size_request(a.w, a.h);
    w.set_margin_start(a.x);
    w.set_margin_top(a.y);
}

/// Settings › Desktop.
pub fn settings() {
    let context = gdk::Display::default().map(|d| d.app_launch_context());
    let command = gio::AppInfo::create_from_commandline("splash-settings desktop", None, gio::AppInfoCreateFlags::NONE);
    if let Err(e) = command.and_then(|c| c.launch(&[], context.as_ref())) {
        eprintln!("splash-shell: cannot open the settings: {e}");
    }
}

/// In the file manager.
fn open(uri: &str) {
    let context = gdk::Display::default().map(|d| d.app_launch_context());
    let result = match gio::AppInfo::default_for_type("inode/directory", false) {
        Some(files) => files.launch_uris(&[uri], context.as_ref()).map_err(|e| e.to_string()),
        None => Err("there is no file manager".into()),
    };
    if let Err(e) = result {
        tell("The Folder Cannot Be Opened", uri, &e);
    }
}

fn tell(title: &str, what: &str, error: &str) {
    eprintln!("splash-shell: {title}: {what}: {error}");
    let n = gio::Notification::new(title);
    n.set_body(Some(&format!("{what}\n{error}")));
    gio::Application::default().inspect(|app| app.send_notification(None, &n));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::*;

    #[test]
    fn switches() {
        let file = std::env::temp_dir().join(format!("splash-desktop-{}.json", std::process::id()));
        let on = switched_on(&file);
        assert!(!on.contains(&"desktop-icons".into()), "off at first");
        assert_eq!(on, ["desktop-this-pc", "desktop-home", "desktop-documents", "desktop-trash", "desktop-drives"]);
        // "yes" is not a switch
        std::fs::write(&file, r#"{"desktop-icons": true, "desktop-home": false, "desktop-music": true, "desktop-trash": "yes", "other": true}"#).unwrap();
        assert_eq!(switched_on(&file), ["desktop-icons", "desktop-this-pc", "desktop-documents", "desktop-music", "desktop-trash", "desktop-drives"]);
        std::fs::remove_file(file).unwrap();
        // every folder has its switch
        assert!(FOLDERS.iter().all(|f| DECLARED.contains(&format!("\"{}\"", f.0))));
    }

    #[test]
    fn which_drives() {
        let json = r#"{"blockdevices":[
            {"path":"/dev/sda","label":null,"fstype":null,"mountpoints":[null],"hotplug":false,"size":500000000000,"parttypename":null,"children":[
                {"path":"/dev/sda1","label":"EFI","fstype":"vfat","mountpoints":[],"hotplug":false,"size":100000000,"parttypename":"EFI System"},
                {"path":"/dev/sda2","label":"root","fstype":"btrfs","mountpoints":["/home","/"],"hotplug":false,"size":100,"parttypename":"Linux filesystem"},
                {"path":"/dev/sda3","label":"other","fstype":"ext4","mountpoints":[],"hotplug":false,"size":100,"parttypename":"Linux filesystem"},
                {"path":"/dev/sda4","label":"Windows","fstype":"ntfs","mountpoints":[],"hotplug":false,"size":100,"parttypename":"Microsoft basic data"},
                {"path":"/dev/sda5","label":null,"fstype":"swap","mountpoints":["[SWAP]"],"hotplug":false,"size":100,"parttypename":"Linux swap"}]},
            {"path":"/dev/sdb","label":null,"fstype":null,"mountpoints":[],"hotplug":true,"size":16000000000,"parttypename":null,"children":[
                {"path":"/dev/sdb1","label":null,"fstype":"exfat","mountpoints":[],"hotplug":false,"size":16000000000,"parttypename":null},
                {"path":"/dev/sdb2","label":"Photos","fstype":"ext4","mountpoints":["/run/media/me/Photos"],"hotplug":true,"size":1,"parttypename":null}]}]}"#;
        let d = drives(json);
        assert_eq!(d.iter().map(|d| (d.device.as_str(), d.removable)).collect::<Vec<_>>(), [("/dev/sda4", false), ("/dev/sdb1", true), ("/dev/sdb2", true)]);
        assert!(d[1].name.contains("16") && d[2].mount == Some("/run/media/me/Photos".into()));
        assert!(drives("oops").is_empty());
    }

    #[test]
    fn which_icons() {
        let home = std::env::temp_dir().join(format!("splash-desktop-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::create_dir_all(home.join("Muziek")).unwrap();
        let on = |keys: &str| keys.split(' ').map(|k| format!("desktop-{k}")).collect::<Vec<_>>();
        let dir = |d| match d {
            glib::UserDirectory::Music => Some(home.join("Muziek")),
            // not set up
            glib::UserDirectory::Documents => Some(home.clone()),
            _ => None,
        };
        let stick = |removable| Drive { device: "/dev/sdb1".into(), name: "Stick".into(), mount: None, removable };
        let names = |keys: &str, drives: &[Drive], full| icons(&on(keys), &home, dir, drives, full).into_iter().map(|i| (i.name, i.icon)).collect::<Vec<_>>();
        let list = |l: &[(&str, &'static str)]| l.iter().map(|(n, i)| (n.to_string(), *i)).collect::<Vec<_>>();
        assert_eq!(names("this-pc home trash", &[stick(true)], false), []);
        assert_eq!(names("icons", &[stick(true)], false), []);
        // no Downloads there
        assert_eq!(
            names("icons this-pc home documents downloads music trash drives", &[stick(true), stick(false)], true),
            list(&[
                ("This PC", "computer"),
                ("Home", "user-home"),
                ("Documents", "folder-documents"),
                ("Muziek", "folder-music"),
                ("Stick", "drive-removable-media"),
                ("Stick", "drive-harddisk"),
                ("Trash", "user-trash-full"),
            ])
        );
        assert_eq!(names("icons trash", &[], false), list(&[("Trash", "user-trash")]));
        assert_eq!(icons(&on("icons this-pc"), &home, dir, &[], false)[0].target, Target::Uri("file:///".into()));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn places() {
        let screen = grid((1280, 800));
        let keys: Vec<String> = (0..20).map(|n| format!("file:///{n}")).collect();
        let at = |s: Option<Slot>| s.map(|s| (s.col, s.row)).unwrap();
        // from the top right down
        let all = arrange(&keys, &vec![], &screen, &[]);
        assert_eq!((at(all[0]), at(all[5]), at(all[6])), ((-1, 0), (-1, 5), (-2, 0)));
        assert_eq!(screen.place(all[0].unwrap(), SIZE), Area { x: 1280 - 16 - 104, y: BAR_HEIGHT + MARGIN, w: 104, h: 104 });
        // where they were put; the others around it
        let kept = vec![(keys[1].clone(), Slot { col: 0, row: -1 }), (keys[2].clone(), Slot { col: -1, row: 0 })];
        let all = arrange(&keys[..4], &kept, &screen, &[]);
        assert_eq!(all.iter().map(|s| at(*s)).collect::<Vec<_>>(), [(-1, 1), (0, -1), (-1, 0), (-1, 2)]);
        // out of the way of a widget, not far
        let widget = Area { x: 1280 - 24 - 160, y: BAR_HEIGHT + 24, w: 160, h: 160 };
        let all = arrange(&keys[..4], &kept, &screen, &[widget]);
        let areas: Vec<Area> = all.iter().map(|s| screen.place(s.unwrap(), SIZE)).collect();
        assert_eq!(at(all[1]), (0, -1));
        assert!((0..4).all(|i| screen.fits(&areas[i], &[&areas[..i], &[widget]].concat())), "{areas:?}");
        assert!(areas[2].x > 800 && areas[2].y < 400, "{areas:?}");
        // a widget over everything, and a screen with room for one
        assert!(arrange(&keys[..4], &kept, &screen, &[screen.area]).iter().all(|s| s.is_some()));
        assert_eq!(arrange(&keys[..3], &vec![], &grid((140, 200)), &[]).iter().flatten().count(), 1);
    }

    #[test]
    fn places_are_kept() {
        let stick = |device: &str| Icon { name: "My Stick".into(), icon: "", target: Target::Drive(Drive { device: device.into(), name: "My Stick".into(), mount: None, removable: true }) };
        let names = keys(&[stick("/dev/sdb1"), stick("/dev/sdc1"), Icon { name: "Trash".into(), icon: "", target: Target::Uri("trash:///".into()) }]);
        assert_eq!(names, ["drive:My Stick", "drive:My Stick#2", "trash:///"]);
        let kept: Kept = names.into_iter().zip([(0, 0), (-1, -3), (4, 2)]).map(|(k, (col, row))| (k, Slot { col, row })).collect();
        assert_eq!(parse(&write(&kept)), kept);
        assert_eq!(parse("1 x a\n1 2\n\n99999 1 a\n"), []);
    }

    /// The icons with a pointer, against a file manager, lsblk, udisksctl
    /// and UDisks of the test:
    ///
    ///     tests/gui.sh
    #[test]
    #[ignore = "needs a display"]
    fn on_the_desktop() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("splash-desktop-gui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["bin", "home/Documents", "config/splashos/settings", "data/applications", "state"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let r = root.display().to_string();
        std::fs::create_dir_all(root.join("share")).unwrap();
        for d in ["icons", "mime"] {
            std::os::unix::fs::symlink(format!("/usr/share/{d}"), root.join("share").join(d)).unwrap();
        }
        let script = |name: &str, body: &str| {
            let p = root.join("bin").join(name);
            std::fs::write(&p, format!("#!/bin/sh\ncd {r}/state\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script("files", "echo \"$@\" >> opened");
        script("lsblk", "cat lsblk 2>/dev/null");
        script("udisksctl", "[ -e busy ] && { echo 'it is busy' >&2; exit 1; }\necho \"$1 $3\" >> asked; [ \"$1\" = mount ] && cp mounted lsblk || cp loose lsblk");
        let answer = |mount: &str| {
            let json = format!(r#"{{"blockdevices":[{{"path":"/dev/sdz1","label":"Stick","fstype":"vfat","mountpoints":[{mount}],"hotplug":true,"size":1,"parttypename":null}}]}}"#);
            assert_eq!(drives(&json).len(), 1);
            json
        };
        let state = |name: &str| root.join("state").join(name);
        std::fs::write(state("loose"), answer("null")).unwrap();
        std::fs::write(state("mounted"), answer("\"/run/media/me/Stick\"")).unwrap();
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("in dbus-run-session");
        for (k, v) in [
            ("PATH", format!("{r}/bin:{}", std::env::var("PATH").unwrap())),
            ("HOME", format!("{r}/home")),
            ("XDG_CONFIG_HOME", format!("{r}/config")),
            ("XDG_DATA_HOME", format!("{r}/data")),
            // icons, but not the file manager of this computer
            ("XDG_DATA_DIRS", format!("{r}/share")),
            ("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nowhere".into()),
        ] {
            std::env::set_var(k, v);
        }
        let set = |json: &str| std::fs::write(settings_path(), json).unwrap();
        let says = |name: &str, line: &str| std::fs::read_to_string(state(name)).unwrap_or_default().lines().last() == Some(line);

        gtk::init().unwrap();
        let app = gio::Application::new(Some("org.splashos.Test"), gio::ApplicationFlags::NON_UNIQUE);
        // for the notifications
        app.register(gio::Cancellable::NONE).unwrap();
        app.set_default();
        let over = gtk::Overlay::builder().child(&gtk::Box::new(gtk::Orientation::Vertical, 0)).build();
        let window = window(&over);
        let tile = |name: &str| with_text::<gtk::Box>(&over, name);
        let icon_of = |name: &str| tile(name).and_then(|t| t.first_child()).and_downcast::<gtk::Image>().and_then(|i| i.icon_name()).map(String::from);
        let double = |name: &str| hands(&[at(&tile(name).unwrap()), "+1".into(), "-1".into(), "+1".into(), "-1".into()]);

        // off; and when drives are on, without a system bus
        let icons = DesktopIcons::new();
        icons.attach(&over, 1280, 800);
        assert!(tile("This PC").is_none());
        set(r#"{"desktop-icons": true}"#);
        until("switched on", || tile("This PC").is_some());
        settle(200);
        icons.clear();
        drop(icons);

        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", session);
        let icons = DesktopIcons::new();
        icons.attach(&over, 1280, 800);
        icons.attach(&over, 1280, 800);
        for name in ["This PC", "Home", "Documents", "Trash"] {
            assert!(tile(name).is_some(), "{name}");
        }
        assert!(tile("Downloads").is_none() && tile("Stick").is_none());

        settle(300);
        // no file manager
        assert!(gio::AppInfo::default_for_type("inode/directory", false).is_none());
        double("This PC");
        std::fs::write(root.join("data/applications/org.x.Files.desktop"), format!("[Desktop Entry]\nType=Application\nName=Files\nExec={r}/bin/files %U\nMimeType=inode/directory;\n")).unwrap();
        std::fs::write(root.join("config/mimeapps.list"), "[Default Applications]\ninode/directory=org.x.Files.desktop\n").unwrap();
        until("a file manager", || gio::AppInfo::default_for_type("inode/directory", false).is_some());
        // one press does nothing
        click(&tile("Home").unwrap(), 1);
        settle(600);
        assert!(!state("opened").exists());
        double("This PC");
        until("the computer", || says("opened", "file:///") || says("opened", "/"));
        settle(500);
        double("Trash");
        until("the trash", || says("opened", "trash:///"));

        // one that does not start
        std::fs::rename(root.join("bin/files"), root.join("bin/away")).unwrap();
        double("Trash");
        settle(500);
        std::fs::rename(root.join("bin/away"), root.join("bin/files")).unwrap();

        // something in the trash
        assert_eq!(icon_of("Trash").as_deref(), Some("user-trash"));
        std::fs::create_dir_all(trash()).unwrap();
        std::fs::write(trash().join("old"), "").unwrap();
        until("a full trash", || icon_of("Trash").as_deref() == Some("user-trash-full"));

        // a stick comes
        let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).unwrap();
        let named = Rc::new(Cell::new(false));
        let n = named.clone();
        let _name = gio::bus_own_name_on_connection(&bus, "org.freedesktop.UDisks2", gio::BusNameOwnerFlags::NONE, move |_, _| n.set(true), |_, _| ());
        until("a UDisks", || named.get());
        std::fs::copy(state("loose"), state("lsblk")).unwrap();
        bus.emit_signal(None, "/org/freedesktop/UDisks2", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded", None).unwrap();
        until("the stick", || tile("Stick").is_some());
        assert_eq!(icon_of("Stick").as_deref(), Some("drive-removable-media"));
        shot(&window, "icons");

        // it cannot be mounted; then it can, and opens
        std::fs::write(state("busy"), "").unwrap();
        double("Stick");
        settle(600);
        assert!(!state("asked").exists());
        std::fs::remove_file(state("busy")).unwrap();
        double("Stick");
        until("mounted", || says("asked", "mount /dev/sdz1"));
        let opened = || says("opened", "file:///run/media/me/Stick") || says("opened", "/run/media/me/Stick");
        until("and open", opened);
        // open already
        std::fs::remove_file(state("opened")).unwrap();
        settle(500);
        double("Stick");
        until("open again", opened);

        // the menu
        let menu = || icons.menu.borrow().clone();
        let items = || every::<gtk::Widget>(&menu().unwrap()).into_iter().filter(|w| w.css_name() == "modelbutton").count();
        click(&tile("Trash").unwrap(), 3);
        until("a menu", || menu().is_some_and(|m| m.is_visible()));
        assert_eq!(items(), 2);
        shot(&window, "menu");
        menu().unwrap().popdown();
        until("no menu", || menu().is_none());
        let pick = |what: &str| {
            click(&tile("Stick").unwrap(), 3);
            until("a menu", || menu().is_some_and(|m| m.is_visible()));
            let menu = menu().unwrap();
            menu.popdown();
            menu.activate_action(what, None).unwrap();
            settle(400);
        };
        std::fs::remove_file(state("opened")).unwrap();
        pick("icon.open");
        until("open from the menu", opened);
        // no Settings, and then there is
        pick("icon.settings");
        script("splash-settings", "echo \"$@\" > settings");
        pick("icon.settings");
        until("the settings", || says("settings", "desktop"));
        std::fs::write(state("busy"), "").unwrap();
        pick("icon.unmount");
        assert!(icons.drives.borrow()[0].mount.is_some());
        std::fs::remove_file(state("busy")).unwrap();
        pick("icon.unmount");
        until("unmounted", || says("asked", "unmount /dev/sdz1") && icons.drives.borrow()[0].mount.is_none());

        // dragged to the bottom left, where it stays; the others too
        let corner = |name: &str| tile(name).map(|t| (t.margin_start(), t.margin_top())).unwrap();
        let trash_was = corner("Trash");
        std::fs::remove_file(state("opened")).unwrap();
        drag(&tile("Home").unwrap(), "40,770");
        until("moved", || corner("Home") == (MARGIN, 800 - MARGIN - SIZE.1));
        assert_eq!(corner("Trash"), trash_was);
        assert!(!state("opened").exists() && every::<gtk::Box>(&over).iter().all(|b| !b.has_css_class("desktop-target")));
        assert!(std::fs::read_to_string(places_path()).unwrap().lines().any(|l| l.starts_with("0 -1 file:")));
        // onto another: beside it
        drag(&tile("Documents").unwrap(), "68,732");
        until("beside it", || corner("Documents") != corner("Home") && corner("Documents").0 < 250);
        shot(&window, "moved");
        // a widget comes there, and goes
        icons.set_widgets(vec![Area { x: 24, y: 616, w: 160, h: 160 }]);
        assert!(corner("Home") != (MARGIN, 800 - MARGIN - SIZE.1));
        icons.set_widgets(vec![]);
        assert_eq!(corner("Home"), (MARGIN, 800 - MARGIN - SIZE.1));

        // the overview comes: seen through, and nothing to press
        icons.set_opacity(0.0);
        assert!(!tile("Home").unwrap().can_target() && tile("Home").unwrap().opacity() == 0.0);
        icons.set_opacity(1.0);
        // a folder more, and it goes on to follow the drives
        set(r#"{"desktop-icons": true, "desktop-documents": false}"#);
        until("one less", || tile("Documents").is_none());
        set(r#"{"desktop-icons": true}"#);
        until("as before", || tile("Documents").is_some());
        // another screen; and off again
        icons.attach(&over, 1280, 300);
        assert!(tile("Home").unwrap().margin_top() + SIZE.1 <= 300);
        set("{}");
        until("switched off", || tile("This PC").is_none());
        window.destroy();
        std::fs::remove_dir_all(root).unwrap();
    }
}
