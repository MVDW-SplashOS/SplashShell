//! Icons on the desktop: This PC, folders of the user, drives and the trash,
//! on the primary monitor from the top right down (the widgets start at the
//! left). Off until switched on in Settings › Desktop, which
//! data/settings/com.splashos.Shell.json declares; Settings writes what was
//! changed to a file that is read here, and followed.
//!
//! A double click opens one in the file manager. Drives (all that Files has
//! in its sidebar) are mounted first when they are not yet; their menu
//! unmounts them. The background has no keyboard, so neither have these.

use crate::apps;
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

/// The n-th place on a screen of this height, from the top right down: the
/// distance from the right and from the top.
fn place(n: i32, height: i32) -> (i32, i32) {
    let top = BAR_HEIGHT + MARGIN;
    let rows = ((height - top - MARGIN) / HEIGHT).max(1);
    (MARGIN + n / rows * WIDTH, top + n % rows * HEIGHT)
}

fn trash() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(glib::user_data_dir);
    data.join("Trash/files")
}

// ---- on the screen ------------------------------------------------------------

pub struct DesktopIcons {
    over: RefCell<Option<gtk::Overlay>>,
    height: Cell<i32>,
    on: RefCell<Vec<String>>,
    drives: RefCell<Vec<Drive>>,
    shown: RefCell<Vec<(Icon, gtk::Box)>>,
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
            height: Cell::new(0),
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

    /// Put them over this wallpaper of a primary monitor `height` high.
    pub fn attach(self: &Rc<Self>, over: &gtk::Overlay, height: i32) {
        let same = self.over.borrow().as_ref() == Some(over) && self.height.get() == height;
        if !same {
            self.clear();
            self.over.replace(Some(over.clone()));
            self.height.set(height);
            self.show();
        }
    }

    /// For the overview without the plugin, which is drawn by the background.
    pub fn set_opacity(&self, opacity: f64) {
        self.opacity.set(opacity);
        for (_, tile) in self.shown.borrow().iter() {
            tile.set_opacity(opacity);
            tile.set_can_target(opacity == 1.0);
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
        for (_, tile) in self.shown.take() {
            over.remove_overlay(&tile);
        }
    }

    fn show(self: &Rc<Self>) {
        let Some(over) = self.over.borrow().clone() else { return };
        let full = std::fs::read_dir(trash()).is_ok_and(|mut d| d.next().is_some());
        let wanted = icons(&self.on.borrow(), &glib::home_dir(), glib::user_special_dir, &self.drives.borrow(), full);
        if self.shown.borrow().iter().map(|(i, _)| i).eq(wanted.iter()) {
            return;
        }
        self.clear();
        let mut shown = Vec::new();
        for (n, icon) in wanted.into_iter().enumerate() {
            let tile = self.tile(&icon);
            let (right, top) = place(n as i32, self.height.get());
            tile.set_margin_end(right);
            tile.set_margin_top(top);
            over.add_overlay(&tile);
            shown.push((icon, tile));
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
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .width_request(WIDTH - 8)
            .height_request(HEIGHT - 8)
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
        tile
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
        assert_eq!(place(0, 800), (MARGIN, BAR_HEIGHT + MARGIN));
        for height in [100, 768, 1080, 2160] {
            let all: Vec<_> = (0..20).map(|n| place(n, height)).collect();
            assert!(height == 100 || all.iter().all(|(_, top)| top + HEIGHT <= height), "{height}");
            assert!((1..20).all(|n| !all[..n].contains(&all[n])), "{height}");
        }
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
        icons.attach(&over, 800);
        assert!(tile("This PC").is_none());
        set(r#"{"desktop-icons": true}"#);
        until("switched on", || tile("This PC").is_some());
        settle(200);
        icons.clear();
        drop(icons);

        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", session);
        let icons = DesktopIcons::new();
        icons.attach(&over, 800);
        icons.attach(&over, 800);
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
        icons.attach(&over, 300);
        assert_eq!(tile("Stick").unwrap().margin_end(), MARGIN + WIDTH);
        set("{}");
        until("switched off", || tile("This PC").is_none());
        window.destroy();
        std::fs::remove_dir_all(root).unwrap();
    }
}
