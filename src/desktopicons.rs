//! Icons on the desktop: This PC, folders of the user, drives, the trash and
//! what is in the Desktop folder, on the primary monitor from the top right
//! down (the widgets start at the left) or where they were dragged to, which
//! is kept in ~/.config/splash-shell/desktop-icons, one per line: `<column>
//! <row> <which>`. They are on the same grid as the widgets (desk.rs), and
//! make way for those. Off until switched on in Settings › Desktop, which
//! data/settings/com.splashos.Shell.json declares; Settings writes what was
//! changed to a file that is read here, and followed.
//!
//! A rectangle drawn on the background selects those it touches, a click one,
//! and with Ctrl one more or less; those selected move and go to the trash
//! together. A double click opens one in the file manager. Drives (all that Files has
//! in its sidebar) are mounted first when they are not yet; their menu
//! unmounts them. The background has no keyboard, so neither have these.
//!
//! Files dragged here from an app go to the Desktop folder, or to the folder,
//! drive or trash whose icon they are dropped on. Those that are here can be
//! dragged to an app in the same way.

use crate::newfile::{self, New};
use crate::{ops, thumbs};
use crate::{apps, ask};
use crate::desk::{self, Area, Block, Corner, Grid, Slot, Span};
use crate::layout::BAR_HEIGHT;
use crate::system::{debounced, run, run_status};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use serde::Deserialize;
use serde_json::Value;
use splash_folder::Look;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const DECLARED: &str = include_str!("../data/settings/com.splashos.Shell.json");
/// An icon has one square of the grid.
const ONE: Span = (1, 1);
/// A press that moves further than this is a drag.
const DRAG: f64 = 8.0;
/// Larger pictures than this get no small one, as in Files.
const MOST_PICTURE: u64 = 60 << 20;
/// More files than this are not looked at.
const MOST_FILES: usize = 200;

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
    File(File),
}

/// Something in the Desktop folder.
#[derive(Clone, Debug, PartialEq)]
struct File {
    path: PathBuf,
    kind: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Icon {
    name: String,
    icon: &'static str,
    target: Target,
    /// the color and the icon a folder was given (in Files)
    look: Look,
}

/// The Desktop folder.
fn desktop_dir() -> PathBuf {
    let home = glib::home_dir();
    // one that is not set up is the home folder itself
    glib::user_special_dir(glib::UserDirectory::Desktop).filter(|d| *d != home).unwrap_or_else(|| home.join("Desktop"))
}

/// What is in it: folders first, then by name.
fn files(dir: &Path) -> Vec<Icon> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let mut all: Vec<_> = all
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            let ask = |flags| gio::File::for_path(&path).query_info(&format!("standard::name,standard::type,standard::content-type,{}", splash_folder::ATTRIBUTE), flags, gio::Cancellable::NONE).ok();
            if name.starts_with('.') || name.ends_with('~') {
                return None;
            }
            // a broken link is there too
            let info = ask(gio::FileQueryInfoFlags::NONE).or_else(|| ask(gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS))?;
            let kind = newfile::content_type(&info).unwrap_or_default();
            Some((kind != FOLDER, glib::FilenameCollationKey::from(name.as_str()), Icon { name, icon: "", target: Target::File(File { path, kind }), look: Look::of(&info) }))
        })
        .take(MOST_FILES)
        .collect();
    all.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    all.into_iter().map(|(_, _, icon)| icon).collect()
}

const FOLDER: &str = "inode/directory";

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

/// The folder it is for, when it is not one on the desktop.
fn local(t: &Target) -> Option<PathBuf> {
    let Target::Uri(uri) = t else { return None };
    gio::File::for_uri(uri).path().filter(|p| p.parent().is_some())
}

/// The icons for these switches. `dir` is where a folder of the user is.
fn icons(on: &[String], home: &Path, dir: impl Fn(glib::UserDirectory) -> Option<PathBuf>, drives: &[Drive], trash_full: bool) -> Vec<Icon> {
    let on = |key: &str| on.iter().any(|k| k == key);
    if !on("desktop-icons") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut add = |name: &str, icon, target| {
        let look = local(&target).map(|p| Look::read(&p)).unwrap_or_default();
        out.push(Icon { name: name.into(), icon, target, look });
    };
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
    Grid::new(screen, BAR_HEIGHT)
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

fn key(path: &Path) -> String {
    gio::File::for_path(path).uri().into()
}

/// What each is called in the file. A drive has another device each time.
fn keys(icons: &[Icon]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for icon in icons {
        let key = match &icon.target {
            Target::Uri(uri) => uri.clone(),
            Target::File(f) => key(&f.path),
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
fn arrange(keys: &[String], kept: &Kept, grid: &Grid, widgets: &[Block]) -> Vec<Option<Slot>> {
    let mut out = vec![None; keys.len()];
    let mut taken = widgets.to_vec();
    let wanted: Vec<Option<Slot>> = keys.iter().map(|k| kept.iter().find(|(key, _)| key == k).map(|(_, slot)| *slot)).collect();
    for (out, slot) in out.iter_mut().zip(&wanted) {
        let Some((slot, block)) = slot.map(|s| (s, grid.block(s, ONE))).filter(|(_, b)| grid.fits(b, &taken)) else { continue };
        *out = Some(slot);
        taken.push(block);
    }
    for (i, slot) in wanted.iter().enumerate().filter(|(_, s)| s.is_some()).chain(wanted.iter().enumerate().filter(|(_, s)| s.is_none())) {
        if out[i].is_some() {
            continue;
        }
        let find = |taken: &[Block]| match slot.map(|s| grid.place(s, ONE)) {
            Some(a) => grid.nearest(ONE, (a.x as f64, a.y as f64), taken),
            None => grid.free(ONE, Corner::TopRight, taken),
        };
        // better over a widget than not at all
        out[i] = find(&taken).or_else(|| find(&taken[widgets.len()..]));
        taken.extend(out[i].map(|s| grid.block(s, ONE)));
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

/// One that is being dragged.
struct Held {
    key: String,
    from: Area,
    outline: gtk::Box,
    slot: Slot,
}

struct Drag {
    squares: gtk::DrawingArea,
    /// where the pointer has the first, from its corner
    grip: (f64, f64),
    /// the one under the pointer is the first
    held: Vec<Held>,
    /// those of them that are files
    files: Vec<PathBuf>,
}

/// What a drag of these icons has with it, for the desktop only: not all of
/// them are files.
#[derive(Clone, Copy, glib::Boxed)]
#[boxed_type(name = "SplashDesktopIcons")]
struct Ours;

/// Where files from an app go when they are dropped.
#[derive(Debug, PartialEq)]
enum Into {
    Folder(PathBuf),
    Trash,
}

/// The rectangle that selects.
struct Band {
    from: (f64, f64),
    /// what was selected before, with Ctrl
    before: Vec<String>,
    drawn: Option<gtk::Box>,
}

pub struct DesktopIcons {
    over: RefCell<Option<gtk::Overlay>>,
    screen: Cell<(i32, i32)>,
    /// where the widgets are
    widgets: RefCell<Vec<Block>>,
    /// where the user put them, also those that are not there now
    kept: RefCell<Kept>,
    /// where the others are, so that one more or less moves none of them
    found: RefCell<Kept>,
    /// follows the Desktop folder, once there is one
    folder: RefCell<Option<gio::FileMonitor>>,
    on: RefCell<Vec<String>>,
    drives: RefCell<Vec<Drive>>,
    shown: RefCell<Vec<Shown>>,
    /// the keys of those that are selected
    chosen: RefCell<Vec<String>>,
    /// draws the rectangle, on `over`
    band: RefCell<Option<gtk::GestureDrag>>,
    /// takes files from apps, on `over`
    drop: RefCell<Option<gtk::DropTarget>>,
    /// icons that are dragged now, here or over a window
    held: RefCell<Option<Drag>>,
    /// shows where those would go: the grid, and the place in it
    hint: RefCell<Option<(gtk::DrawingArea, gtk::Box)>>,
    menu: RefCell<Option<gtk::PopoverMenu>>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    /// of the folders that are not on the desktop itself
    looks: RefCell<HashMap<PathBuf, gio::FileMonitor>>,
    /// follows UDisks once drives are to be shown
    following: Cell<bool>,
    /// for that: it closes when nobody has it
    bus: RefCell<Option<gio::DBusConnection>>,
    opacity: Cell<f64>,
    /// small pictures of files: the time of the file, None when it has none
    pictures: RefCell<HashMap<PathBuf, (i64, Option<gdk::Texture>)>>,
    /// they are being made, one after the other
    making: Cell<bool>,
}

/// What a file on the desktop is a picture of: its time, and whether it is a
/// video. None when it gets no small picture.
fn pictured(file: &File) -> Option<(i64, bool)> {
    let video = file.kind.starts_with("video/");
    if !video && !file.kind.starts_with("image/") {
        return None;
    }
    let m = file.path.metadata().ok().filter(|m| m.is_file() && m.len() > 0 && (video || m.len() <= MOST_PICTURE))?;
    Some((std::os::unix::fs::MetadataExt::mtime(&m), video))
}

/// A small picture, for a thread.
fn picture(path: &Path, video: bool, time: i64) -> Option<(glib::Bytes, [i32; 3], bool)> {
    let b = thumbs::load(path, video, time)?;
    Some((b.read_pixel_bytes(), [b.width(), b.height(), b.rowstride()], b.has_alpha()))
}

impl DesktopIcons {
    pub fn new() -> Rc<DesktopIcons> {
        let this = Rc::new(DesktopIcons {
            over: RefCell::default(),
            screen: Cell::new((0, 0)),
            widgets: RefCell::default(),
            kept: RefCell::new(parse(&std::fs::read_to_string(places_path()).unwrap_or_default())),
            found: RefCell::default(),
            folder: RefCell::default(),
            on: RefCell::default(),
            drives: RefCell::default(),
            shown: RefCell::default(),
            chosen: RefCell::default(),
            band: RefCell::default(),
            drop: RefCell::default(),
            held: RefCell::default(),
            hint: RefCell::default(),
            menu: RefCell::default(),
            monitors: RefCell::default(),
            looks: RefCell::default(),
            following: Cell::new(false),
            bus: RefCell::default(),
            opacity: Cell::new(1.0),
            pictures: RefCell::default(),
            making: Cell::new(false),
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
        let weak = Rc::downgrade(&this);
        this.watch(&desktop_dir(), move || {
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
            self.follow_band(over);
            self.follow_drop(over);
            self.over.replace(Some(over.clone()));
            self.screen.set((width, height));
            self.show();
        }
    }

    /// The widgets are here now.
    pub fn set_widgets(self: &Rc<Self>, blocks: Vec<Block>) {
        if *self.widgets.borrow() != blocks {
            self.widgets.replace(blocks);
            self.show();
        }
    }

    /// For the overview, which hides them.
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
        self.follow_looks(wanted.iter().filter_map(|i| local(&i.target)).collect());
        let mut wanted = wanted;
        if self.shows_files() {
            let dir = desktop_dir();
            self.follow_folder(&dir);
            wanted.extend(files(&dir));
        }
        let (grid, keys) = (grid(self.screen.get()), keys(&wanted));
        let slots = {
            let (kept, mut found) = (self.kept.borrow(), self.found.borrow_mut());
            let is_kept = |key: &String| kept.iter().any(|(k, _)| k == key);
            found.retain(|(key, _)| keys.contains(key) && !is_kept(key));
            let slots = arrange(&keys, &[&kept[..], &found].concat(), &grid, &self.widgets.borrow());
            let new: Kept = keys.iter().zip(&slots).filter_map(|(k, s)| Some((k.clone(), (*s)?))).filter(|(k, _)| !is_kept(k) && !found.iter().any(|(f, _)| f == k)).collect();
            found.extend(new);
            slots
        };
        let wanted: Vec<_> = wanted.into_iter().zip(keys).zip(slots).filter_map(|((icon, key), slot)| Some((icon, key, slot?))).collect();
        if self.shown.borrow().iter().map(|s| (&s.icon, s.slot)).eq(wanted.iter().map(|(icon, _, slot)| (icon, *slot))) {
            // but what is in a file may be new
            self.make_pictures();
            return;
        }
        self.clear();
        let mut shown = Vec::new();
        for (icon, key, slot) in wanted {
            let tile = self.tile(&icon);
            if self.held.borrow().as_ref().is_some_and(|d| d.held.iter().any(|h| h.key == key)) {
                tile.add_css_class("held");
            }
            put(&tile, grid.place(slot, ONE));
            over.add_overlay(&tile);
            shown.push(Shown { icon, key, slot, tile });
        }
        self.shown.replace(shown);
        let there = |key: &String| self.shown.borrow().iter().any(|s| s.key == *key);
        let chosen = self.chosen.borrow().iter().filter(|k| there(k)).cloned().collect();
        self.choose(chosen);
        self.set_opacity(self.opacity.get());
        let is_shown = |p: &PathBuf| self.shown.borrow().iter().any(|s| matches!(&s.icon.target, Target::File(f) if f.path == *p));
        self.pictures.borrow_mut().retain(|p, _| is_shown(p));
        self.shown.borrow().iter().for_each(|s| self.set_picture(s));
        self.make_pictures();
    }

    // ---- small pictures -----------------------------------------------------------------

    /// The one there is, also when the file has changed: a new one follows.
    fn set_picture(&self, s: &Shown) {
        let Target::File(f) = &s.icon.target else { return };
        if !s.icon.look.is_plain() {
            return;
        }
        let Some(image) = s.tile.first_child().and_downcast::<gtk::Image>() else { return };
        match self.pictures.borrow().get(&f.path) {
            Some((_, Some(t))) => image.set_paintable(Some(t)),
            Some((_, None)) => image.set_from_gicon(&gio::content_type_get_icon(&f.kind)),
            None => {}
        }
    }

    fn make_pictures(self: &Rc<Self>) {
        if self.making.replace(true) {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut later = false;
            loop {
                let now = glib::DateTime::now_utc().map_or(0, |t| t.to_unix());
                let next = this.shown.borrow().iter().find_map(|s| {
                    let Target::File(f) = &s.icon.target else { return None };
                    let (time, video) = pictured(f)?;
                    if this.pictures.borrow().get(&f.path).is_some_and(|(t, _)| *t == time) {
                        return None;
                    }
                    // still being written, a download
                    if (0..2).contains(&(now - time)) {
                        later = true;
                        return None;
                    }
                    Some((f.path.clone(), video, time))
                });
                let Some((path, video, time)) = next else { break };
                let p = path.clone();
                let made = gio::spawn_blocking(move || picture(&p, video, time)).await.ok().flatten();
                let texture = made.map(|(data, [w, h, stride], alpha)| {
                    let format = if alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
                    gdk::MemoryTexture::new(w, h, format, &data, stride as usize).upcast()
                });
                this.pictures.borrow_mut().insert(path.clone(), (time, texture));
                this.shown.borrow().iter().filter(|s| matches!(&s.icon.target, Target::File(f) if f.path == path)).for_each(|s| this.set_picture(s));
            }
            this.making.set(false);
            if later {
                let weak = Rc::downgrade(&this);
                glib::timeout_add_seconds_local_once(2, move || {
                    if let Some(this) = weak.upgrade() {
                        this.make_pictures();
                    }
                });
            }
        });
    }

    // ---- selecting --------------------------------------------------------------------

    /// These are selected now, and no others.
    fn choose(&self, keys: Vec<String>) {
        for s in self.shown.borrow().iter() {
            if keys.contains(&s.key) {
                s.tile.add_css_class("chosen");
            } else {
                s.tile.remove_css_class("chosen");
            }
        }
        self.chosen.replace(keys);
    }

    fn key_of(&self, tile: &gtk::Widget) -> Option<String> {
        self.shown.borrow().iter().find(|s| s.tile == *tile).map(|s| s.key.clone())
    }

    /// The one that was pressed; one of several that are selected keeps them.
    fn choose_with(&self, tile: &gtk::Widget) {
        if let Some(key) = self.key_of(tile).filter(|k| !self.chosen.borrow().contains(k)) {
            self.choose(vec![key]);
        }
    }

    /// Is there nothing here but the wallpaper?
    fn is_free(&self, x: f64, y: f64) -> bool {
        let grid = grid(self.screen.get());
        let icons = self.shown.borrow().iter().map(|s| grid.block(s.slot, ONE)).collect::<Vec<_>>();
        let widgets = self.widgets.borrow();
        !icons.iter().chain(widgets.iter()).any(|b| {
            let a = grid.place(Slot { col: b.col, row: b.row }, b.span);
            meets(&a, (x, y), (x, y))
        })
    }

    fn follow_band(self: &Rc<Self>, over: &gtk::Overlay) {
        if let Some(old) = self.band.take() {
            if let Some(w) = old.widget() {
                w.remove_controller(&old);
            }
        }
        let drag = gtk::GestureDrag::new();
        let band: Rc<RefCell<Option<Band>>> = Rc::default();
        let (weak, b) = (Rc::downgrade(self), band.clone());
        drag.connect_drag_begin(move |g, x, y| {
            let Some(this) = weak.upgrade() else { return };
            if this.opacity.get() < 1.0 || this.shown.borrow().is_empty() || !this.is_free(x, y) {
                return;
            }
            let before = if with_ctrl(g) { this.chosen.borrow().clone() } else { vec![] };
            b.replace(Some(Band { from: (x, y), before, drawn: None }));
        });
        let (weak, b) = (Rc::downgrade(self), band.clone());
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(this), Some(band)) = (weak.upgrade(), &mut *b.borrow_mut()) else { return };
            let Some(over) = this.over.borrow().clone() else { return };
            if band.drawn.is_none() && dx.hypot(dy) <= DRAG {
                return;
            }
            let drawn = band.drawn.get_or_insert_with(|| {
                this.close_menu();
                g.set_state(gtk::EventSequenceState::Claimed);
                let drawn = gtk::Box::builder().can_target(false).css_classes(["desktop-band"]).build();
                over.add_overlay(&drawn);
                drawn
            });
            let (w, h) = this.screen.get();
            let to = ((band.from.0 + dx).clamp(0.0, w as f64), (band.from.1 + dy).clamp(0.0, h as f64));
            let (a, b) = ((band.from.0.min(to.0), band.from.1.min(to.1)), (band.from.0.max(to.0), band.from.1.max(to.1)));
            put(drawn, Area { x: a.0 as i32, y: a.1 as i32, w: ((b.0 - a.0) as i32).max(1), h: ((b.1 - a.1) as i32).max(1) });
            let grid = grid(this.screen.get());
            let mut chosen = band.before.clone();
            chosen.extend(this.shown.borrow().iter().filter(|s| meets(&grid.place(s.slot, ONE), a, b) && !band.before.contains(&s.key)).map(|s| s.key.clone()));
            this.choose(chosen);
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            let (Some(this), Some(Band { before, drawn, .. })) = (weak.upgrade(), band.take()) else { return };
            match drawn {
                Some(d) => {
                    if let Some(over) = d.parent().and_downcast::<gtk::Overlay>() {
                        over.remove_overlay(&d);
                    }
                }
                // a click beside them
                None => this.choose(before),
            }
        });
        over.add_controller(drag.clone());
        self.band.replace(Some(drag));
    }

    // ---- files from apps ----------------------------------------------------------------

    fn follow_drop(self: &Rc<Self>, over: &gtk::Overlay) {
        self.show_hint(None);
        if let Some(old) = self.drop.take() {
            if let Some(w) = old.widget() {
                w.remove_controller(&old);
            }
        }
        let t = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
        t.set_types(&[gdk::FileList::static_type(), Ours::static_type()]);
        // to have what is dragged before it is dropped
        t.set_preload(true);
        // on Wayland only what was answered last is left of it later
        let offered = Rc::new(Cell::new(gdk::DragAction::empty()));
        let (weak, o) = (Rc::downgrade(self), offered.clone());
        t.connect_accept(move |_, d| {
            o.set(d.actions());
            let Some(this) = weak.upgrade() else { return false };
            let there = this.opacity.get() == 1.0 && this.on.borrow().iter().any(|k| k == "desktop-icons");
            there && (this.held.borrow().is_some() || d.formats().union_deserialize_types().contains_type(gdk::FileList::static_type()))
        });
        let weak = Rc::downgrade(self);
        let over_it = move |t: &gtk::DropTarget, x: f64, y: f64| {
            let Some(this) = weak.upgrade() else { return gdk::DragAction::empty() };
            if this.held.borrow().is_some() {
                let onto = this.held_onto(x, y);
                this.show_held(Some((x, y)).filter(|_| onto.is_none()));
                this.mark(onto.as_ref().map(|(tile, _)| tile));
                if onto.is_none() {
                    // only their place changes
                    return if offered.get().contains(gdk::DragAction::MOVE) { gdk::DragAction::MOVE } else { gdk::DragAction::COPY };
                }
            } else {
                this.show_hint(Some((x, y)));
            }
            let to = this.goes_to(x, y);
            let ours = this.held.borrow().as_ref().map(|d| d.files.clone());
            let files = ours.or_else(|| t.value_as::<gdk::FileList>().map(|l| paths(&l)));
            let moves = |to: &Into| match (to, &files) {
                (Into::Folder(to), Some(files)) => same_disk(files, to),
                _ => true,
            };
            match to {
                None => gdk::DragAction::empty(),
                Some(to) if offered.get().contains(gdk::DragAction::MOVE) && (moves(&to) || !offered.get().contains(gdk::DragAction::COPY)) => gdk::DragAction::MOVE,
                Some(_) => gdk::DragAction::COPY,
            }
        };
        let f = over_it.clone();
        t.connect_enter(f);
        t.connect_motion(over_it);
        let weak = Rc::downgrade(self);
        t.connect_leave(move |_| {
            let Some(this) = weak.upgrade() else { return };
            this.show_hint(None);
            this.show_held(None);
        });
        let weak = Rc::downgrade(self);
        t.connect_drop(move |t, v, x, y| {
            let Some(this) = weak.upgrade() else { return false };
            this.show_hint(None);
            // with Ctrl only copying is offered
            let may_move = t.current_drop().is_none_or(|d| d.actions().contains(gdk::DragAction::MOVE));
            // files that stay here are copied with it, all else only moves
            let copies = !may_move && this.shows_files() && this.held.borrow().as_ref().is_some_and(|d| !d.files.is_empty());
            if this.held.borrow().is_some() && this.held_onto(x, y).is_none() && !copies {
                this.show_held(Some((x, y)));
                let held = this.let_go();
                this.drop_all(&held);
                return true;
            }
            let ours = this.held.borrow().as_ref().map(|d| d.files.clone());
            let Some(files) = ours.or_else(|| v.get::<gdk::FileList>().ok().map(|l| paths(&l))) else { return false };
            let Some(to) = this.goes_to(x, y).filter(|_| !files.is_empty()) else { return false };
            this.bring(files, to, may_move, (x, y));
            true
        });
        over.add_controller(t.clone());
        self.drop.replace(Some(t));
    }

    /// The icon here that files can be dropped on, and where they go then.
    fn takes_files(&self, x: f64, y: f64) -> Option<(gtk::Box, Into)> {
        let grid = grid(self.screen.get());
        let shown = self.shown.borrow();
        let s = shown.iter().find(|s| meets(&grid.place(s.slot, ONE), (x, y), (x, y)))?;
        let to = match &s.icon.target {
            Target::Uri(uri) if uri.starts_with("trash:") => Into::Trash,
            // nothing of the user goes to the top of the system
            Target::Uri(uri) => Into::Folder(gio::File::for_uri(uri).path().filter(|p| p.parent().is_some())?),
            Target::File(f) => Some(Into::Folder(f.path.clone())).filter(|_| f.kind == FOLDER)?,
            Target::Drive(d) => Into::Folder(d.mount.clone()?),
        };
        Some((s.tile.clone(), to))
    }

    /// The same for the icons that are dragged: not onto one of themselves,
    /// and only when all of them are files.
    fn held_onto(&self, x: f64, y: f64) -> Option<(gtk::Box, Into)> {
        let (tile, to) = self.takes_files(x, y)?;
        let (held, shown) = (self.held.borrow(), self.shown.borrow());
        let is_held = |s: &Shown| held.as_ref().is_some_and(|d| d.held.iter().any(|h| h.key == s.key));
        let fits = shown.iter().filter(|s| is_held(s)).all(|s| s.tile != tile && matches!(s.icon.target, Target::File(_)));
        fits.then_some((tile, to))
    }

    fn goes_to(&self, x: f64, y: f64) -> Option<Into> {
        // not to where they would not be seen
        self.takes_files(x, y).map(|(_, to)| to).or_else(|| self.shows_files().then(|| Into::Folder(desktop_dir())))
    }

    /// This one takes what is dragged.
    fn mark(&self, onto: Option<&gtk::Box>) {
        for s in self.shown.borrow().iter() {
            if onto == Some(&s.tile) {
                s.tile.add_css_class("into");
            } else {
                s.tile.remove_css_class("into");
            }
        }
    }

    /// Shows where files would go when they are dropped here.
    fn show_hint(&self, at: Option<(f64, f64)>) {
        let onto = at.and_then(|(x, y)| self.takes_files(x, y)).map(|(tile, _)| tile);
        self.mark(onto.as_ref());
        let grid = grid(self.screen.get());
        let free = at.filter(|_| onto.is_none() && self.shows_files()).and_then(|at| self.near(&grid, at, &self.taken(&grid, &[])));
        let mut hint = self.hint.borrow_mut();
        let Some(slot) = free else {
            if let Some((squares, outline)) = hint.take() {
                if let Some(over) = squares.parent().and_downcast::<gtk::Overlay>() {
                    over.remove_overlay(&squares);
                    over.remove_overlay(&outline);
                }
            }
            return;
        };
        let Some(over) = self.over.borrow().clone() else { return };
        let (_, outline) = hint.get_or_insert_with(|| {
            let (squares, outline) = (desk::squares(grid, self.screen.get()), desk::outline(true));
            over.add_overlay(&outline);
            over.add_overlay(&squares);
            // right over the wallpaper
            squares.insert_after(&over, over.child().as_ref());
            (squares, outline)
        });
        put(outline, grid.place(slot, ONE));
    }

    /// As in Files: within a disk things move, otherwise they are copied.
    /// What has a name that is taken gets another.
    fn bring(self: &Rc<Self>, files: Vec<PathBuf>, to: Into, may_move: bool, at: (f64, f64)) {
        let to = match to {
            Into::Trash => return files.iter().for_each(|f| self.trash(f)),
            Into::Folder(to) => to,
        };
        let desktop = desktop_dir();
        let here = to == desktop;
        if here {
            if let Err(e) = std::fs::create_dir_all(&to) {
                return tell("The Desktop Folder Cannot Be Made", &to.to_string_lossy(), &e.to_string());
            }
        }
        let moving = may_move && same_disk(&files, &to);
        // there already: only their place changes
        let mut there: Vec<PathBuf> = files.iter().filter(|f| here && moving && f.parent() == Some(&to)).cloned().collect();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let busy = Rc::new(Cell::new(true));
            let (b, title) = (busy.clone(), format!("{} {}", if moving { "Moving" } else { "Copying" }, if files.len() == 1 { "1 Item".into() } else { format!("{} Items", files.len()) }));
            let id = format!("bring-{}", glib::monotonic_time());
            let (i, name) = (id.clone(), to.file_name().unwrap_or_default().to_string_lossy().into_owned());
            // what is large only shows up when it is complete
            glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
                if b.get() {
                    let n = gio::Notification::new(&title);
                    n.set_body(Some(&format!("To “{name}”")));
                    gio::Application::default().inspect(|app| app.send_notification(Some(&i), &n));
                }
            });
            let report = gio::spawn_blocking(move || ops::transfer(&files, &to, moving, ops::Taken::KeepBoth, &ops::Progress::default())).await.unwrap_or_default();
            busy.set(false);
            gio::Application::default().inspect(|app| app.withdraw_notification(&id));
            if here {
                there.extend(report.moved.into_iter().map(|(_, to)| to));
                this.put_files(&there, at);
                this.choose(there.iter().map(|p| key(p)).collect());
            }
            if !report.errors.is_empty() {
                tell(if moving { "Not Everything Was Moved" } else { "Not Everything Was Copied" }, "", &report.errors.join("\n"));
            }
        });
    }

    /// Are the files of the user on the desktop?
    pub fn shows_files(&self) -> bool {
        let on = self.on.borrow();
        ["desktop-icons", "desktop-files"].iter().all(|k| on.iter().any(|o| o == k))
    }

    /// Home, Documents and so on: only how they look, not what is in them.
    fn follow_looks(self: &Rc<Self>, folders: Vec<PathBuf>) {
        let mut all = self.looks.borrow_mut();
        all.retain(|p, _| folders.contains(p));
        for p in folders {
            if all.contains_key(&p) {
                continue;
            }
            let Ok(m) = gio::File::for_path(&p).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) else { continue };
            let weak = Rc::downgrade(self);
            let changed = debounced(200, move || {
                let Some(this) = weak.upgrade() else { return };
                this.show();
            });
            let folder = p.clone();
            m.connect_changed(move |_, f, _, what| {
                if what == gio::FileMonitorEvent::AttributeChanged && f.path().as_ref() == Some(&folder) {
                    changed();
                }
            });
            all.insert(p, m);
        }
    }

    /// What `watch` follows is only the folder itself while it was not there.
    fn follow_folder(self: &Rc<Self>, dir: &Path) {
        if self.folder.borrow().is_some() && dir.is_dir() {
            return;
        }
        let monitor = Some(dir).filter(|d| d.is_dir()).and_then(|d| gio::File::for_path(d).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE).ok());
        let weak = Rc::downgrade(self);
        let changed = debounced(200, move || {
            let Some(this) = weak.upgrade() else { return };
            this.show();
        });
        if let Some(m) = &monitor {
            m.connect_changed(move |_, _, _, _| changed());
        }
        self.folder.replace(monitor);
    }

    // ---- making files -----------------------------------------------------------------

    /// What an item of the menu "New File" says (newfile.rs), near `at`.
    pub fn create(self: &Rc<Self>, what: &str, at: (f64, f64)) {
        if what == newfile::TEMPLATES {
            let Some(dir) = newfile::templates() else { return };
            return match std::fs::create_dir_all(&dir) {
                Ok(()) => open(&gio::File::for_path(dir).uri()),
                Err(e) => tell("The Folder Cannot Be Opened", &dir.to_string_lossy(), &e.to_string()),
            };
        }
        let Some(new) = New::parse(what) else { return };
        let dir = desktop_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return tell("The Desktop Folder Cannot Be Made", &dir.to_string_lossy(), &e.to_string());
        }
        let name = ask::free_name(&dir.join(new.name())).file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (this, title) = (self.clone(), new.title());
        ask::name(title, "C_reate", &dir.clone(), &name, None, move |name| {
            let to = dir.join(&name);
            glib::spawn_future_local(async move {
                let path = to.clone();
                // a template can be large
                match gio::spawn_blocking(move || new.make(&path)).await {
                    Ok(Ok(())) => this.put_files(&[to], at),
                    Ok(Err(e)) => tell("The File Was Not Made", &name, &e.to_string()),
                    Err(_) => tell("The File Was Not Made", &name, ""),
                }
            });
        });
    }

    /// The squares that have something, not counting these icons.
    fn taken(&self, grid: &Grid, not: &[String]) -> Vec<Block> {
        let mut taken = self.widgets.borrow().clone();
        taken.extend(self.shown.borrow().iter().filter(|s| !not.contains(&s.key)).map(|s| grid.block(s.slot, ONE)));
        taken
    }

    /// The free place around this point.
    fn near(&self, grid: &Grid, (x, y): (f64, f64), taken: &[Block]) -> Option<Slot> {
        let half = (grid.step - grid.gap) as f64 / 2.0;
        grid.nearest(ONE, (x - half, y - half), taken)
    }

    /// New files go where the menu was, or where they were dropped.
    fn put_files(self: &Rc<Self>, paths: &[PathBuf], at: (f64, f64)) {
        let (grid, keys) = (grid(self.screen.get()), paths.iter().map(|p| key(p)).collect::<Vec<_>>());
        // they can be there already, somewhere else
        let mut taken = self.taken(&grid, &keys);
        self.kept.borrow_mut().retain(|(k, _)| !keys.contains(k));
        for key in keys {
            let Some(slot) = self.near(&grid, at, &taken) else { break };
            taken.push(grid.block(slot, ONE));
            self.kept.borrow_mut().push((key, slot));
        }
        self.save();
        self.show();
    }

    fn rename(self: &Rc<Self>, file: &File) {
        let (Some(dir), Some(old)) = (file.path.parent().map(Path::to_path_buf), file.path.file_name().map(|n| n.to_string_lossy().into_owned())) else { return };
        let (this, from, was) = (self.clone(), file.path.clone(), old.clone());
        ask::name("Rename", "_Rename", &dir.clone(), &old, Some(&old), move |name| {
            let to = dir.join(&name);
            if to == from {
                return;
            }
            let flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE;
            if let Err(e) = gio::File::for_path(&from).move_(&gio::File::for_path(&to), flags, gio::Cancellable::NONE, None) {
                return tell("The Name Did Not Change", &was, e.message());
            }
            // it stays where it is
            for places in [&this.kept, &this.found] {
                places.borrow_mut().iter_mut().filter(|(k, _)| *k == key(&from)).for_each(|(k, _)| *k = key(&to));
            }
            this.save();
            this.show();
        });
    }

    fn trash(self: &Rc<Self>, path: &Path) {
        let (this, path) = (self.clone(), path.to_path_buf());
        glib::spawn_future_local(async move {
            if let Err(e) = gio::File::for_path(&path).trash_future(glib::Priority::DEFAULT).await {
                tell("Not Moved to the Trash", &path.file_name().unwrap_or_default().to_string_lossy(), e.message());
            }
            this.show();
        });
    }

    /// Without files that are gone from the desktop.
    fn save(&self) {
        let dir = desktop_dir();
        let gone = |key: &str| gio::File::for_uri(key).path().is_some_and(|p| p.parent() == Some(&dir) && p.symlink_metadata().is_err());
        let mut kept = self.kept.borrow_mut();
        kept.retain(|(key, _)| !key.starts_with("file:") || !gone(key));
        crate::widgets::save(&places_path(), &write(&kept));
    }

    fn tile(self: &Rc<Self>, icon: &Icon) -> gtk::Box {
        let image = gtk::Image::builder().pixel_size(56).build();
        // as wide as the tile, whatever the name
        let label = gtk::Label::builder().label(&icon.name).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(1).tooltip_text(&icon.name).build();
        if !icon.look.is_plain() {
            let base = if icon.icon.is_empty() { gio::content_type_get_icon(FOLDER) } else { gio::ThemedIcon::new(icon.icon).upcast() };
            image.set_paintable(Some(&splash_folder::Folder::new(&icon.look, Some(base), &image)));
        } else if let Target::File(f) = &icon.target {
            image.set_from_gicon(&gio::content_type_get_icon(&f.kind));
        } else {
            image.set_icon_name(Some(icon.icon));
        }
        if matches!(icon.target, Target::File(_)) {
            // what it ends in is worth seeing
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        }
        let tile = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .css_classes(["desktop-icon"])
            .build();
        tile.append(&image);
        tile.append(&label);
        let click = gtk::GestureClick::new();
        let (weak, i) = (Rc::downgrade(self), icon.clone());
        click.connect_released(move |g, presses, _, _| {
            let (Some(this), Some(tile)) = (weak.upgrade(), g.widget()) else { return };
            let more = with_ctrl(g);
            match presses {
                1 => {
                    let Some(key) = this.key_of(&tile) else { return };
                    let mut chosen = if more { this.chosen.borrow().clone() } else { vec![] };
                    match chosen.iter().position(|k| *k == key) {
                        Some(i) => drop(chosen.remove(i)),
                        None => chosen.push(key),
                    }
                    this.choose(chosen);
                }
                2 if !more => this.open(&i),
                _ => (),
            }
        });
        tile.add_controller(click);
        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (weak, i) = (Rc::downgrade(self), icon.clone());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let (Some(this), Some(tile)) = (weak.upgrade(), g.widget()) else { return };
            this.choose_with(&tile);
            this.open_menu(&tile, &i);
        });
        tile.add_controller(right);
        self.follow_drag(&tile);
        tile
    }

    /// Drag it to another place, with the others that are selected; outlines
    /// show where they go. It is a drag as between apps, so that files can go
    /// to a window too.
    fn follow_drag(self: &Rc<Self>, tile: &gtk::Box) {
        let drag = gtk::GestureDrag::new();
        let weak = Rc::downgrade(self);
        // an app may not have said that it is done with the last one
        drag.connect_drag_begin(move |_, _, _| drop(weak.upgrade().map(|this| this.let_go())));
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(this), Some(tile), Some(at)) = (weak.upgrade(), g.widget(), g.start_point()) else { return };
            if dx.hypot(dy) <= DRAG || this.held.borrow().is_some() {
                return;
            }
            // no longer a press
            g.set_state(gtk::EventSequenceState::Claimed);
            this.take(g, &tile, at);
        });
        tile.add_controller(drag);
    }

    /// Pick up the one with the pointer, and the others that are selected.
    fn take(self: &Rc<Self>, gesture: &gtk::GestureDrag, tile: &gtk::Widget, grip: (f64, f64)) {
        let (Some(over), Some(device), Some(surface)) = (self.over.borrow().clone(), gesture.device(), tile.native().and_then(|n| n.surface())) else { return };
        self.close_menu();
        self.choose_with(tile);
        let grid = grid(self.screen.get());
        let (mut held, mut files, mut pictures) = (vec![], vec![], vec![]);
        for s in self.shown.borrow().iter().filter(|s| s.tile == *tile || self.chosen.borrow().contains(&s.key)) {
            let from = grid.place(s.slot, ONE);
            let one = Held { key: s.key.clone(), from, outline: desk::outline(true), slot: s.slot };
            // as they are now, not as they look while they are away
            pictures.push((gtk::WidgetPaintable::new(Some(&s.tile)).current_image(), from));
            if let Target::File(f) = &s.icon.target {
                files.push(f.path.clone());
            }
            held.insert(if s.tile == *tile { 0 } else { held.len() }, one);
        }
        let Some(first) = held.first().map(|h| h.from) else { return };
        // the places of the user and drives stay what they are: only files go to apps
        let mut content = vec![gdk::ContentProvider::for_value(&Ours.to_value())];
        if !files.is_empty() {
            let list: Vec<gio::File> = files.iter().map(gio::File::for_path).collect();
            content.insert(0, gdk::ContentProvider::for_value(&gdk::FileList::from_array(&list).to_value()));
        }
        // with Ctrl Wayfire picks the first (splash-windows)
        let actions = gdk::DragAction::COPY | gdk::DragAction::MOVE;
        let Some(drag) = gdk::Drag::begin(&surface, &device, &gdk::ContentProvider::new_union(&content), actions, 0.0, 0.0) else { return };
        // their pictures, as they were beside each other
        let corner = pictures.iter().fold((first.x, first.y), |c, (_, a)| (c.0.min(a.x), c.1.min(a.y)));
        let all = gtk::Fixed::new();
        for (picture, a) in &pictures {
            let p = gtk::Picture::for_paintable(picture);
            p.set_size_request(a.w, a.h);
            all.put(&p, (a.x - corner.0) as f64, (a.y - corner.1) as f64);
        }
        drag.set_hotspot(first.x - corner.0 + grip.0 as i32, first.y - corner.1 + grip.1 as i32);
        gtk::DragIcon::for_drag(&drag).set_child(Some(&all));

        let squares = desk::squares(grid, self.screen.get());
        held.iter().for_each(|h| over.add_overlay(&h.outline));
        over.add_overlay(&squares);
        // right over the wallpaper
        squares.insert_after(&over, over.child().as_ref());
        for s in self.shown.borrow().iter().filter(|s| held.iter().any(|h| h.key == s.key)) {
            s.tile.add_css_class("held");
        }
        self.held.replace(Some(Drag { squares, grip, held, files }));
        // a quick one can be over a window before anything is heard of it here
        self.show_held(None);
        // dropped in an app, or nowhere: they stay where they are
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| drop(weak.upgrade().map(|this| this.let_go())));
        // GDK keeps the drag as long as it lasts
        let weak = Rc::downgrade(self);
        drag.connect_dnd_finished(move |_| drop(weak.upgrade().map(|this| this.let_go())));

        // the button comes up elsewhere: no gesture hears of it
        let tile = tile.clone();
        glib::idle_add_local_once(move || {
            for w in [tile.upcast_ref(), over.upcast_ref::<gtk::Widget>()] {
                let all = w.observe_controllers();
                (0..all.n_items()).filter_map(|i| all.item(i).and_downcast::<gtk::Gesture>()).for_each(|g| g.reset());
            }
        });
    }

    /// The drag is over.
    fn let_go(&self) -> Vec<Held> {
        let Some(Drag { squares, held, .. }) = self.held.take() else { return vec![] };
        if let Some(over) = squares.parent().and_downcast::<gtk::Overlay>() {
            over.remove_overlay(&squares);
            held.iter().for_each(|h| over.remove_overlay(&h.outline));
        }
        self.mark(None);
        self.shown.borrow().iter().for_each(|s| s.tile.remove_css_class("held"));
        held
    }

    /// Where they go when they are dropped here, with the pointer at `at`.
    fn show_held(&self, at: Option<(f64, f64)>) {
        let mut drag = self.held.borrow_mut();
        let Some(Drag { squares, grip, held, .. }) = &mut *drag else { return };
        squares.set_visible(at.is_some());
        held.iter().for_each(|h| h.outline.set_visible(at.is_some()));
        let (Some((x, y)), Some(first)) = (at, held.first().map(|h| h.from)) else { return };
        let grid = grid(self.screen.get());
        let keys: Vec<String> = held.iter().map(|h| h.key.clone()).collect();
        let mut taken = self.taken(&grid, &keys);
        let by = (x - grip.0 - first.x as f64, y - grip.1 - first.y as f64);
        for h in held {
            let Some(slot) = grid.nearest(ONE, (h.from.x as f64 + by.0, h.from.y as f64 + by.1), &taken) else { return };
            h.slot = slot;
            taken.push(grid.block(slot, ONE));
            put(&h.outline, grid.place(slot, ONE));
        }
    }

    fn drop_all(self: &Rc<Self>, held: &[Held]) {
        {
            let mut shown = self.shown.borrow_mut();
            let mut kept = self.kept.borrow_mut();
            // the others stay where they are too, instead of moving up
            for s in shown.iter_mut() {
                let to = held.iter().find(|h| s.key == h.key).map(|h| h.slot);
                s.slot = to.unwrap_or(s.slot);
                match kept.iter_mut().find(|(key, _)| *key == s.key) {
                    Some(k) => k.1 = to.unwrap_or(k.1),
                    None => kept.push((s.key.clone(), s.slot)),
                }
            }
        }
        self.save();
        let grid = grid(self.screen.get());
        self.shown.borrow().iter().for_each(|s| put(&s.tile, grid.place(s.slot, ONE)));
        self.show();
    }

    fn open(self: &Rc<Self>, icon: &Icon) {
        match &icon.target {
            Target::Uri(uri) => open(uri),
            Target::File(f) => open_file(f),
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
        let chosen: Vec<Icon> = self.shown.borrow().iter().filter(|s| self.chosen.borrow().contains(&s.key)).map(|s| s.icon.clone()).collect();
        let many = chosen.len() > 1;
        let this = self.clone();
        let all = if many { chosen.clone() } else { vec![icon.clone()] };
        add("open", &if many { format!("Open {} Items", all.len()) } else { "Open".into() }, Box::new(move || all.iter().for_each(|i| this.open(i))));
        let files: Vec<File> = chosen.iter().filter_map(|i| if let Target::File(f) = &i.target { Some(f.clone()) } else { None }).collect();
        if many {
            if !files.is_empty() {
                let (this, label) = (self.clone(), if files.len() == 1 { "Move 1 File to Trash".into() } else { format!("Move {} Files to Trash", files.len()) });
                add("trash", &label, Box::new(move || files.iter().for_each(|f| this.trash(&f.path))));
            }
        } else if let Target::Drive(d @ Drive { mount: Some(_), .. }) = &icon.target {
            let (this, d) = (self.clone(), d.clone());
            add("unmount", "Unmount", Box::new(move || this.unmount(&d)));
        } else if let Target::File(f) = &icon.target {
            let (this, file) = (self.clone(), f.clone());
            add("rename", "Rename…", Box::new(move || this.rename(&file)));
            let (this, file) = (self.clone(), f.clone());
            add("trash", "Move to Trash", Box::new(move || this.trash(&file.path)));
        }
        add("settings", "Desktop Settings…", Box::new(settings));
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.insert_action_group("icon", Some(&actions));
        popover.add_css_class("dash-menu");
        self.close_menu();
        // not on the icon, which can go before the menu
        let (Some(over), Some(parent)) = (self.over.borrow().clone(), tile.parent()) else { return };
        let Some(at) = tile.compute_bounds(&parent) else { return };
        popover.set_parent(&over);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(at.x() as i32, at.y() as i32, at.width() as i32, at.height() as i32)));
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |p| {
            let Some(this) = weak.upgrade().filter(|this| this.menu.borrow().as_ref() == Some(p)) else { return };
            this.close_menu();
        });
        self.menu.replace(Some(popover.clone()));
        popover.popup();
    }

    fn close_menu(&self) {
        // no longer borrowed when it says that it closed
        let menu = self.menu.take();
        menu.into_iter().for_each(desk::retire);
    }
}

/// Is Ctrl held? The background has no keyboard, so GTK only knows when no app
/// has the focus.
fn with_ctrl(g: &impl IsA<gtk::EventController>) -> bool {
    g.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) || crate::wayfire::ctrl()
}

fn paths(list: &gdk::FileList) -> Vec<PathBuf> {
    list.files().iter().filter_map(|f| f.path()).collect()
}

/// Are these on the disk of the folder `to`? It need not exist yet.
fn same_disk(files: &[PathBuf], to: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let to = to.ancestors().find_map(|p| p.metadata().ok()).map(|m| m.dev());
    files.iter().all(|f| f.symlink_metadata().is_ok_and(|m| Some(m.dev()) == to))
}

/// Does this area touch the rectangle from `a` to `b`?
fn meets(area: &Area, a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 < (area.x + area.w) as f64 && b.0 >= area.x as f64 && a.1 < (area.y + area.h) as f64 && b.1 >= area.y as f64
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

/// With its app. Programs are not started, only opened as the files they
/// are, as in Files.
fn open_file(file: &File) {
    let target = gio::File::for_path(&file.path);
    if file.kind == FOLDER {
        return open(&target.uri());
    }
    let context = gdk::Display::default().map(|d| d.app_launch_context());
    let result = match gio::AppInfo::default_for_type(&file.kind, false) {
        Some(app) => app.launch(&[target], context.as_ref()).map_err(|e| e.to_string()),
        None => Err("No installed app opens this kind of file.".into()),
    };
    if let Err(e) = result {
        tell("The File Cannot Be Opened", &file.path.file_name().unwrap_or_default().to_string_lossy(), &e);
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
        assert_eq!(on, ["desktop-files", "desktop-this-pc", "desktop-home", "desktop-documents", "desktop-trash", "desktop-drives"]);
        // "yes" is not a switch
        std::fs::write(&file, r#"{"desktop-icons": true, "desktop-home": false, "desktop-music": true, "desktop-trash": "yes", "other": true}"#).unwrap();
        assert_eq!(switched_on(&file), ["desktop-icons", "desktop-files", "desktop-this-pc", "desktop-documents", "desktop-music", "desktop-trash", "desktop-drives"]);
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
    fn files_of_the_user() {
        let dir = std::env::temp_dir().join(format!("splash-desktop-files-{}", std::process::id()));
        assert_eq!(files(&dir), []);
        for d in ["b folder", "A folder", ".git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for (f, text) in [("note 10.txt", "x"), ("note 2.txt", ""), (".hidden", ""), ("old.txt~", "")] {
            std::fs::write(dir.join(f), text).unwrap();
        }
        std::os::unix::fs::symlink("/nowhere", dir.join("lost")).unwrap();
        let all = files(&dir);
        assert_eq!(all.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["A folder", "b folder", "lost", "note 2.txt", "note 10.txt"]);
        let kind = |n: usize| match &all[n].target {
            Target::File(f) => f.kind.as_str(),
            _ => panic!(),
        };
        // one without a byte in it is a text too
        assert_eq!((kind(0), kind(3), kind(4)), (FOLDER, "text/plain", "text/plain"));
        assert!(keys(&all)[0].ends_with("/A%20folder"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn places() {
        let screen = grid((1280, 800));
        let keys: Vec<String> = (0..20).map(|n| format!("file:///{n}")).collect();
        let at = |s: Option<Slot>| s.map(|s| (s.col, s.row)).unwrap();
        // from the top right down
        let all = arrange(&keys, &vec![], &screen, &[]);
        assert_eq!((at(all[0]), at(all[5]), at(all[6])), ((-1, 0), (-1, 5), if screen.rows > 6 { (-1, 6) } else { (-2, 0) }));
        assert_eq!(screen.block(all[0].unwrap(), ONE), Block { col: screen.cols - 1, row: 0, span: ONE });
        // where they were put; the others around it
        let kept = vec![(keys[1].clone(), Slot { col: 0, row: -1 }), (keys[2].clone(), Slot { col: -1, row: 0 })];
        let all = arrange(&keys[..4], &kept, &screen, &[]);
        assert_eq!(all.iter().map(|s| at(*s)).collect::<Vec<_>>(), [(-1, 1), (0, -1), (-1, 0), (-1, 2)]);
        // out of the way of a widget, not far
        let widget = screen.block(Slot { col: -1, row: 0 }, (2, 2));
        let all = arrange(&keys[..4], &kept, &screen, &[widget]);
        let blocks: Vec<Block> = all.iter().map(|s| screen.block(s.unwrap(), ONE)).collect();
        assert_eq!(at(all[1]), (0, -1));
        assert!((0..4).all(|i| screen.fits(&blocks[i], &[&blocks[..i], &[widget]].concat())), "{blocks:?}");
        assert!(blocks[2].col >= screen.cols - 3 && blocks[2].row < 3, "{blocks:?}");
        // a widget over everything, and a screen with room for one
        assert!(arrange(&keys[..4], &kept, &screen, &[Block { col: 0, row: 0, span: (screen.cols, screen.rows) }]).iter().all(|s| s.is_some()));
        assert_eq!(arrange(&keys[..3], &vec![], &grid((140, 200)), &[]).iter().flatten().count(), 1);
    }

    #[test]
    fn places_are_kept() {
        let stick = |device: &str| Icon { name: "My Stick".into(), icon: "", target: Target::Drive(Drive { device: device.into(), name: "My Stick".into(), mount: None, removable: true }), look: Look::default() };
        let names = keys(&[stick("/dev/sdb1"), stick("/dev/sdc1"), Icon { name: "Trash".into(), icon: "", target: Target::Uri("trash:///".into()), look: Look::default() }]);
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
        // no Settings, and then there is; the window of a real one would lie
        // over this one
        if glib::find_program_in_path("splash-settings").is_some() {
            script("splash-settings", "exit 1");
        }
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
        let (here, low) = (grid((1280, 800)), Slot { col: 0, row: -1 });
        let (at_low, side) = (here.place(low, ONE), here.size(ONE).0);
        until("moved", || corner("Home") == (at_low.x, at_low.y));
        assert_eq!(corner("Trash"), trash_was);
        assert!(!state("opened").exists() && every::<gtk::Box>(&over).iter().all(|b| !b.has_css_class("desktop-target")));
        assert!(std::fs::read_to_string(places_path()).unwrap().lines().any(|l| l.starts_with("0 -1 file:")));
        // onto another: beside it
        drag(&tile("Documents").unwrap(), "68,732");
        until("beside it", || corner("Documents") != corner("Home") && corner("Documents").0 < 250);
        shot(&window, "moved");
        // a widget comes there, and goes
        icons.set_widgets(vec![here.block(low, (2, 2))]);
        assert!(corner("Home") != (at_low.x, at_low.y));
        icons.set_widgets(vec![]);
        assert_eq!(corner("Home"), (at_low.x, at_low.y));

        // several: a rectangle from the wallpaper over two of them
        let chosen = || {
            let mut on: Vec<String> = icons.shown.borrow().iter().filter(|s| s.tile.has_css_class("chosen")).map(|s| s.icon.name.clone()).collect();
            on.sort();
            on
        };
        let (pc, bin) = (corner("This PC"), corner("Trash"));
        let band = |keep: bool| {
            let mut steps = vec![format!("{},{}", pc.0 - 60, pc.1 + 10), "+1".into(), format!("{},{}", pc.0 + 20, bin.1 + 20), "w150".into()];
            steps.extend((!keep).then(|| "-1".to_string()));
            hands(&steps);
        };
        band(true);
        assert!(every::<gtk::Box>(&over).iter().any(|b| b.has_css_class("desktop-band")));
        shot(&window, "band");
        hands(&["-1".into()]);
        settle(100);
        let all = chosen();
        assert!(all.len() >= 2 && all.contains(&"This PC".to_string()) && all.contains(&"Trash".to_string()), "{all:?}");
        assert!(!all.contains(&"Home".to_string()) && !every::<gtk::Box>(&over).iter().any(|b| b.has_css_class("desktop-band")));
        // a click takes one, a click beside them none
        click(&tile("Stick").unwrap(), 1);
        settle(100);
        assert_eq!(chosen(), ["Stick"]);
        hands(&[format!("{},{}", pc.0 - 40, bin.1), "+1".into(), "-1".into()]);
        settle(100);
        assert!(chosen().is_empty());
        band(false);
        assert_eq!(chosen(), all);
        // one menu for all
        click(&tile("Trash").unwrap(), 3);
        until("a menu", || menu().is_some_and(|m| m.is_visible()));
        assert_eq!((items(), chosen()), (2, all.clone()));
        shot(&window, "menu-of-many");
        menu().unwrap().popdown();
        until("no menu", || menu().is_none());
        // they move together, as they were
        drag(&tile("This PC").unwrap(), &format!("{},{}", pc.0 + side / 2 - 3 * here.step, pc.1 + side / 2));
        until("moved together", || corner("This PC") == (pc.0 - 3 * here.step, pc.1) && corner("Trash") == (bin.0 - 3 * here.step, bin.1));
        assert_eq!(chosen(), all);
        shot(&window, "moved-together");
        // files from an app: next to each other where they are dropped, under
        // a free name; on a folder, in there; on the trash, in there
        let from = root.join("home/from");
        std::fs::create_dir_all(from.join("deep")).unwrap();
        std::fs::create_dir_all(root.join("home/Desktop")).unwrap();
        for (f, text) in [("from/a.txt", "new"), ("from/b.txt", "b"), ("from/deep/c", "c"), ("Desktop/a.txt", "old"), ("from/d.txt", "d"), ("from/e.txt", "e")] {
            std::fs::write(root.join("home").join(f), text).unwrap();
        }
        until("the old one", || tile("a.txt").is_some());
        let read = |f: &str| std::fs::read_to_string(root.join("home").join(f)).unwrap_or_default();
        let place = |col, row| {
            let a = here.place(Slot { col, row }, ONE);
            ((a.x + side / 2) as f64, (a.y + side / 2) as f64)
        };
        let to = |(x, y): (f64, f64)| icons.goes_to(x, y).unwrap();
        let free = place(3, 3);
        icons.show_hint(Some(free));
        assert!(every::<gtk::Box>(&over).iter().any(|b| b.has_css_class("desktop-target")));
        shot(&window, "hint");
        icons.show_hint(None);
        assert!(!every::<gtk::Box>(&over).iter().any(|b| b.has_css_class("desktop-target")));
        icons.bring(["a.txt", "b.txt", "deep"].map(|f| from.join(f)).to_vec(), to(free), true, free);
        until("dropped", || ["a (2).txt", "b.txt", "deep"].iter().all(|n| tile(n).is_some()));
        assert_eq!((read("Desktop/a.txt"), read("Desktop/a (2).txt"), read("Desktop/deep/c")), ("old".into(), "new".into(), "c".into()));
        assert!(!from.join("a.txt").exists() && !from.join("deep").exists());
        assert_eq!(corner("a (2).txt"), (here.place(Slot { col: 3, row: 3 }, ONE).x, here.place(Slot { col: 3, row: 3 }, ONE).y));
        assert_eq!(chosen(), ["a (2).txt", "b.txt", "deep"]);
        // one that is here already only changes its place
        let other = place(5, 1);
        icons.bring(vec![root.join("home/Desktop/b.txt")], to(other), true, other);
        until("another place", || corner("b.txt") == (here.place(Slot { col: 5, row: 1 }, ONE).x, here.place(Slot { col: 5, row: 1 }, ONE).y));
        assert_eq!(read("Desktop/b.txt"), "b");
        // with Ctrl: a copy
        let onto = |name: &str| (corner(name).0 as f64 + 40.0, corner(name).1 as f64 + 40.0);
        assert_eq!(to(onto("deep")), Into::Folder(root.join("home/Desktop/deep")));
        icons.bring(vec![from.join("d.txt")], to(onto("deep")), false, onto("deep"));
        until("in the folder", || read("Desktop/deep/d.txt") == "d" && from.join("d.txt").exists());
        // a file is no folder: beside it
        assert_eq!(to(onto("b.txt")), Into::Folder(root.join("home/Desktop")));
        assert_eq!(to(onto("This PC")), Into::Folder(root.join("home/Desktop")));
        assert_eq!(to(onto("Trash")), Into::Trash);
        // with the pointer: a file from here into the folder; what is no file
        // goes beside it
        drag(&tile("b.txt").unwrap(), &at(&tile("deep").unwrap()));
        until("dragged into it", || read("Desktop/deep/b.txt") == "b" && tile("b.txt").is_none());
        let was = corner("deep");
        drag(&tile("Home").unwrap(), &at(&tile("deep").unwrap()));
        until("beside the folder", || corner("Home") != (at_low.x, at_low.y));
        assert!(corner("deep") == was && corner("Home") != was && icons.held.borrow().is_none());
        assert!(!every::<gtk::Box>(&over).iter().any(|b| b.has_css_class("desktop-target") || b.has_css_class("held") || b.has_css_class("into")));
        // the folder into itself: it stays
        icons.bring(vec![root.join("home/Desktop/deep")], to(onto("deep")), true, onto("deep"));
        settle(400);
        assert_eq!(read("Desktop/deep/c"), "c");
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
        assert!(tile("Home").unwrap().margin_top() + side <= 300);
        set("{}");
        until("switched off", || tile("This PC").is_none());
        window.destroy();
        std::fs::remove_dir_all(root).unwrap();
    }
}
