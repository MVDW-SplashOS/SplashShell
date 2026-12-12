//! App indicators (tray icons) in the top bar: the StatusNotifierItem
//! protocol that KDE, Electron, Qt and libappindicator apps speak, with
//! their menus (com.canonical.dbusmenu). The shell is both the watcher, to
//! which the apps announce themselves, and the host that shows them.
//!
//! A click does what the app wants from one (open its window) or, when it
//! wants nothing, opens its menu; the other button always opens the menu.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::{Rc, Weak};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const XML: &str = r#"<node><interface name="org.kde.StatusNotifierWatcher">
<method name="RegisterStatusNotifierItem"><arg name="service" type="s" direction="in"/></method>
<method name="RegisterStatusNotifierHost"><arg name="service" type="s" direction="in"/></method>
<property name="RegisteredStatusNotifierItems" type="as" access="read"/>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
<property name="ProtocolVersion" type="i" access="read"/>
<signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
<signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
<signal name="StatusNotifierHostRegistered"/>
</interface></node>"#;
/// The same interface under two names.
const ITEM: [&str; 2] = ["org.kde.StatusNotifierItem", "org.freedesktop.StatusNotifierItem"];
const MENU: &str = "com.canonical.dbusmenu";
const ICON: i32 = 16;
/// No more than these: one broken app must not fill the bar or the memory.
const MOST: usize = 32;
const MOST_ENTRIES: usize = 500;

type Props = HashMap<String, glib::Variant>;

pub struct Tray {
    pub widget: gtk::Box,
    bus: RefCell<Option<gio::DBusConnection>>,
    items: RefCell<Vec<Rc<Item>>>,
}

struct Item {
    key: String,
    bus: gio::DBusConnection,
    name: String,
    path: String,
    interface: Cell<&'static str>,
    button: gtk::Button,
    image: gtk::Image,
    label: gtk::Label,
    menu_path: RefCell<Option<String>>,
    /// wants its menu on a click
    is_menu: Cell<bool>,
    popover: RefCell<Option<gtk::PopoverMenu>>,
    waiting: Cell<bool>,
    subscription: RefCell<Option<gio::SignalSubscriptionId>>,
    /// stops watching for the end of the app
    unwatch: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Tray {
    pub fn new() -> Rc<Tray> {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        widget.add_css_class("tray");
        let tray = Rc::new(Tray { widget, bus: RefCell::default(), items: RefCell::default() });
        tray.serve();
        tray
    }

    fn serve(self: &Rc<Self>) {
        let info = gio::DBusNodeInfo::for_xml(XML).ok().and_then(|n| n.lookup_interface(WATCHER)).expect("the interface");
        let (weak, named) = (Rc::downgrade(self), Rc::downgrade(self));
        gio::bus_own_name(
            gio::BusType::Session,
            WATCHER,
            gio::BusNameOwnerFlags::NONE,
            move |bus, _| {
                let (calls, props) = (weak.clone(), weak.clone());
                let r = bus
                    .register_object(WATCHER_PATH, &info)
                    .method_call(move |bus, sender, _, _, method, args, call| {
                        if let (Some(t), "RegisterStatusNotifierItem") = (calls.upgrade(), method) {
                            let service = args.child_value(0).get::<String>().unwrap_or_default();
                            t.add(&bus, sender.unwrap_or_default(), &service);
                        }
                        call.return_value(None);
                    })
                    .property(move |_, _, _, _, name| match name {
                        "RegisteredStatusNotifierItems" => props.upgrade().map(|t| t.keys()).unwrap_or_default().to_variant(),
                        "ProtocolVersion" => 0i32.to_variant(),
                        _ => true.to_variant(),
                    })
                    .build();
                match (r, weak.upgrade()) {
                    (Ok(_), Some(t)) => {
                        t.bus.replace(Some(bus));
                    }
                    (Err(e), _) => eprintln!("splash-shell: no app indicators: {e}"),
                    _ => {}
                }
            },
            move |_, _| {
                if let Some(t) = named.upgrade() {
                    t.signal("StatusNotifierHostRegistered", None);
                }
            },
            |_, _| eprintln!("splash-shell: something else shows the app indicators"),
        );
    }

    fn keys(&self) -> Vec<String> {
        self.items.borrow().iter().map(|i| i.key.clone()).collect()
    }

    fn signal(&self, name: &str, key: Option<&str>) {
        if let Some(b) = self.bus.borrow().as_ref() {
            let _ = b.emit_signal(None, WATCHER_PATH, WATCHER, name, key.map(|k| (k,).to_variant()).as_ref());
        }
    }

    fn add(self: &Rc<Self>, bus: &gio::DBusConnection, sender: &str, service: &str) {
        let Some((name, path)) = address(sender, service) else {
            eprintln!("splash-shell: an app indicator with a strange address: {service:?}");
            return;
        };
        let key = format!("{name}{path}");
        // apps register again when they are not sure
        if let Some(i) = self.items.borrow().iter().find(|i| i.key == key) {
            i.refresh_soon();
            return;
        }
        if self.items.borrow().len() >= MOST {
            return;
        }
        let image = gtk::Image::builder().pixel_size(ICON).build();
        let label = gtk::Label::builder().visible(false).max_width_chars(24).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&image);
        content.append(&label);
        let button = gtk::Button::builder().child(&content).visible(false).css_classes(["panel-button", "tray-item"]).build();
        self.widget.append(&button);
        let item = Rc::new(Item {
            key: key.clone(), bus: bus.clone(), name: name.clone(), path, interface: Cell::new(ITEM[0]), button, image, label, menu_path: RefCell::default(), is_menu: Cell::new(false),
            popover: RefCell::default(), waiting: Cell::new(false), subscription: RefCell::default(), unwatch: RefCell::default(),
        });
        item.wire();
        let (weak, k) = (Rc::downgrade(self), key.clone());
        let watch = gio::bus_watch_name_on_connection(bus, &name, gio::BusNameWatcherFlags::NONE, |_, _, _| {}, move |_, _| {
            if let Some(t) = weak.upgrade() {
                t.remove(&k);
            }
        });
        item.unwatch.replace(Some(Box::new(move || gio::bus_unwatch_name(watch))));
        self.items.borrow_mut().push(item.clone());
        item.refresh_soon();
        self.signal("StatusNotifierItemRegistered", Some(&key));
    }

    fn remove(&self, key: &str) {
        let Some(i) = self.items.borrow().iter().position(|i| i.key == key) else { return };
        let item = self.items.borrow_mut().remove(i);
        item.close_menu();
        if let Some(s) = item.subscription.take() {
            item.bus.signal_unsubscribe(s);
        }
        if let Some(unwatch) = item.unwatch.take() {
            unwatch();
        }
        self.widget.remove(&item.button);
        self.signal("StatusNotifierItemUnregistered", Some(key));
    }
}

/// Where the item is: apps give the path of an object of theirs
/// (libappindicator), a bus name, or both.
fn address(sender: &str, service: &str) -> Option<(String, String)> {
    let (name, path) = match service.find('/') {
        Some(0) => (sender, service),
        Some(i) => service.split_at(i),
        None if service.is_empty() => (sender, "/StatusNotifierItem"),
        None => (service, "/StatusNotifierItem"),
    };
    (gio::dbus_is_name(name) && glib::Variant::is_object_path(path)).then(|| (name.into(), path.into()))
}

impl Item {
    fn wire(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        // New..: something of it changed; they do not say what it is now
        let id = self.bus.signal_subscribe(Some(&self.name), None, None, Some(&self.path), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, _| {
            if let Some(i) = weak.upgrade() {
                i.refresh_soon();
            }
        });
        self.subscription.replace(Some(id));

        let weak = Rc::downgrade(self);
        self.button.connect_clicked(move |_| {
            if let Some(i) = weak.upgrade() {
                i.activate();
            }
        });
        // one for each: a gesture for any button stays with the first click
        for button in [gdk::BUTTON_SECONDARY, gdk::BUTTON_MIDDLE] {
            let click = gtk::GestureClick::builder().button(button).propagation_phase(gtk::PropagationPhase::Capture).build();
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |g, _, _, _| {
                let Some(i) = weak.upgrade() else { return };
                g.set_state(gtk::EventSequenceState::Claimed);
                if button == gdk::BUTTON_SECONDARY {
                    i.open_menu();
                } else {
                    i.call("SecondaryActivate", (0i32, 0i32).to_variant(), |_| {});
                }
            });
            self.button.add_controller(click);
        }
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, dx, dy| {
            if let Some(i) = weak.upgrade() {
                for (d, way) in [(dx, "horizontal"), (dy, "vertical")] {
                    if d != 0.0 {
                        i.call("Scroll", (d.signum() as i32, way).to_variant(), |_| {});
                    }
                }
            }
            glib::Propagation::Stop
        });
        self.button.add_controller(scroll);
    }

    fn call(&self, method: &str, args: glib::Variant, done: impl FnOnce(Result<glib::Variant, glib::Error>) + 'static) {
        self.bus.call(Some(&self.name), &self.path, self.interface.get(), method, Some(&args), None, gio::DBusCallFlags::NO_AUTO_START, 5000, gio::Cancellable::NONE, done);
    }

    /// Several changes come together.
    fn refresh_soon(self: &Rc<Self>) {
        if self.waiting.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || {
            if let Some(i) = weak.upgrade() {
                i.waiting.set(false);
                i.refresh(0);
            }
        });
    }

    fn refresh(self: &Rc<Self>, which: usize) {
        let weak = Rc::downgrade(self);
        let args = (ITEM[which],).to_variant();
        self.bus.call(Some(&self.name), &self.path, "org.freedesktop.DBus.Properties", "GetAll", Some(&args), None, gio::DBusCallFlags::NO_AUTO_START, 5000, gio::Cancellable::NONE, move |r| {
            let Some(i) = weak.upgrade() else { return };
            let props = r.ok().and_then(|v| v.child_value(0).get::<Props>()).filter(|p| !p.is_empty());
            match props {
                Some(p) => {
                    i.interface.set(ITEM[which]);
                    i.show(&p);
                }
                None if which == 0 => i.refresh(1),
                None => {}
            }
        });
    }

    fn show(&self, p: &Props) {
        let text = |k: &str| p.get(k).and_then(|v| v.get::<String>()).unwrap_or_default();
        let status = text("Status");
        let alert = status == "NeedsAttention";
        let (path, scale) = (text("IconThemePath"), self.button.scale_factor());
        let of = |kind: &str| icon(&path, &text(&format!("{kind}IconName")), scale).or_else(|| p.get(&format!("{kind}IconPixmap")).and_then(|v| pixmap(v, ICON * scale)));
        match alert.then(|| of("Attention")).flatten().or_else(|| of("")) {
            Some(i) => self.image.set_paintable(Some(&i)),
            None => self.image.set_icon_name(Some("application-x-executable-symbolic")),
        }
        if alert { self.button.add_css_class("attention") } else { self.button.remove_css_class("attention") }
        let label = text("XAyatanaLabel");
        self.label.set_text(&label);
        self.label.set_visible(!label.is_empty());
        let title = [text("Title"), text("Id")].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
        self.button.set_tooltip_text(Some(&title));
        self.button.update_property(&[gtk::accessible::Property::Label(&title)]);
        // Passive: nothing to tell now
        self.button.set_visible(status != "Passive");
        self.is_menu.set(p.get("ItemIsMenu").and_then(|v| v.get::<bool>()).unwrap_or(false));
        // KDE's way to say that there is none
        let menu = p.get("Menu").and_then(|v| v.str().map(String::from)).filter(|m| m.len() > 1 && m != "/NO_DBUSMENU");
        self.menu_path.replace(menu);
    }

    fn activate(self: &Rc<Self>) {
        if self.is_menu.get() && self.menu_path.borrow().is_some() {
            return self.open_menu();
        }
        let context = WidgetExt::display(&self.button).app_launch_context();
        if let Some(token) = context.startup_notify_id(None::<&gio::AppInfo>, &[]) {
            self.call("ProvideXdgActivationToken", (token.as_str(),).to_variant(), |_| {});
        }
        let weak = Rc::downgrade(self);
        self.call("Activate", (0i32, 0i32).to_variant(), move |r| {
            // libappindicator's do not have it
            if let (Err(_), Some(i)) = (r, weak.upgrade()) {
                i.open_menu();
            }
        });
    }

    // ---- the menu ----

    fn menu_call(&self, method: &str, args: glib::Variant, done: impl FnOnce(Option<glib::Variant>) + 'static) {
        let path = self.menu_path.borrow().clone();
        match path {
            Some(p) => self.bus.call(Some(&self.name), &p, MENU, method, Some(&args), None, gio::DBusCallFlags::NO_AUTO_START, 3000, gio::Cancellable::NONE, move |r| done(r.ok())),
            None => done(None),
        }
    }

    fn event(&self, id: i32, what: &str) {
        // the data is a variant in the message: any will do
        self.menu_call("Event", (id, what, 0i32.to_variant(), 0u32).to_variant(), |_| {});
    }

    fn open_menu(self: &Rc<Self>) {
        if self.popover.borrow().is_some() {
            return self.close_menu();
        }
        if self.menu_path.borrow().is_none() {
            // it draws one itself
            return self.call("ContextMenu", (0i32, 0i32).to_variant(), |_| {});
        }
        let weak = Rc::downgrade(self);
        // apps fill it when asked
        self.menu_call("AboutToShow", (0i32,).to_variant(), move |_| {
            if let Some(i) = weak.upgrade() {
                i.load_menu(true);
            }
        });
    }

    fn load_menu(self: &Rc<Self>, first: bool) {
        let weak = Rc::downgrade(self);
        let args = (0i32, -1i32, Vec::<String>::new()).to_variant();
        self.menu_call("GetLayout", args, move |r| {
            let (Some(i), Some(r)) = (weak.upgrade(), r) else { return };
            let mut left = MOST_ENTRIES;
            let Some(root) = entry(&r.child_value(1), 0, &mut left) else { return };
            let mut empty = Vec::new();
            root.unfilled(&mut empty);
            if first && !empty.is_empty() {
                // submenus filled when asked, too (Qt): all of them, then again
                let todo = Rc::new(Cell::new(empty.len()));
                for id in empty {
                    let (weak, todo) = (Rc::downgrade(&i), todo.clone());
                    i.menu_call("AboutToShow", (id,).to_variant(), move |_| {
                        todo.set(todo.get() - 1);
                        if let Some(i) = weak.upgrade().filter(|_| todo.get() == 0) {
                            i.load_menu(false);
                        }
                    });
                }
                return;
            }
            i.show_menu(&root);
        });
    }

    fn show_menu(self: &Rc<Self>, root: &Entry) {
        let actions = gio::SimpleActionGroup::new();
        let model = model(&root.children, &actions, &Rc::downgrade(self));
        let popover = gtk::PopoverMenu::from_model(Some(&model));
        popover.set_has_arrow(false);
        popover.add_css_class("dash-menu");
        popover.insert_action_group("tray", Some(&actions));
        popover.set_parent(&self.button);
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |_| {
            let weak = weak.clone();
            // the click that closed it still has to reach its entry
            glib::idle_add_local_once(move || {
                if let Some(i) = weak.upgrade() {
                    i.close_menu();
                    i.event(0, "closed");
                }
            });
        });
        self.close_menu();
        self.event(0, "opened");
        self.popover.replace(Some(popover.clone()));
        popover.popup();
    }

    fn close_menu(&self) {
        if let Some(p) = self.popover.take() {
            p.unparent();
        }
    }
}

/// One entry of a menu.
#[derive(Debug, Default, PartialEq)]
struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    separator: bool,
    submenu: bool,
    /// radio, on
    check: Option<(bool, bool)>,
    children: Vec<Entry>,
}

impl Entry {
    fn unfilled(&self, out: &mut Vec<i32>) {
        if self.submenu && self.children.is_empty() {
            out.push(self.id);
        }
        self.children.iter().for_each(|c| c.unfilled(out));
    }
}

/// From (ia{sv}av); hidden ones are left out.
fn entry(v: &glib::Variant, depth: usize, left: &mut usize) -> Option<Entry> {
    if v.type_().as_str() != "(ia{sv}av)" || depth > 8 || *left == 0 {
        return None;
    }
    *left -= 1;
    let p: Props = v.child_value(1).get()?;
    let text = |k: &str| p.get(k).and_then(|v| v.get::<String>()).unwrap_or_default();
    let flag = |k: &str| p.get(k).and_then(|v| v.get::<bool>()).unwrap_or(true);
    if !flag("visible") {
        return None;
    }
    let on = p.get("toggle-state").and_then(|v| v.get::<i32>()) == Some(1);
    let children = v.child_value(2);
    Some(Entry {
        id: v.child_value(0).get()?,
        label: text("label"),
        enabled: flag("enabled"),
        separator: text("type") == "separator",
        submenu: text("children-display") == "submenu" && depth > 0,
        check: match text("toggle-type").as_str() {
            "checkmark" => Some((false, on)),
            "radio" => Some((true, on)),
            _ => None,
        },
        children: children.iter().filter_map(|c| entry(&c.as_variant()?, depth + 1, left)).collect(),
    })
}

/// The entries as a GTK menu: sections between the separators.
fn model(entries: &[Entry], actions: &gio::SimpleActionGroup, item: &Weak<Item>) -> gio::Menu {
    let menu = gio::Menu::new();
    for part in entries.split(|e| e.separator).filter(|p| !p.is_empty()) {
        let section = gio::Menu::new();
        for e in part {
            if e.submenu || !e.children.is_empty() {
                section.append_submenu(Some(&e.label), &model(&e.children, actions, item));
                continue;
            }
            let name = format!("i{}", e.id);
            let (action, target) = match e.check {
                None => (gio::SimpleAction::new(&name, None), ""),
                Some((false, on)) => (gio::SimpleAction::new_stateful(&name, None, &on.to_variant()), ""),
                Some((true, on)) => (gio::SimpleAction::new_stateful(&name, Some(glib::VariantTy::STRING), &(if on { "on" } else { "off" }).to_variant()), "::on"),
            };
            action.set_enabled(e.enabled);
            let (item, id) = (item.clone(), e.id);
            action.connect_activate(move |_, _| {
                if let Some(i) = item.upgrade() {
                    i.event(id, "clicked");
                }
            });
            actions.add_action(&action);
            section.append(Some(&e.label), Some(&format!("tray.{name}{target}")));
        }
        menu.append_section(None, &section);
    }
    menu
}

/// An icon by name, from the app's own folder first, or a file.
fn icon(folder: &str, name: &str, scale: i32) -> Option<gdk::Paintable> {
    if name.is_empty() {
        return None;
    }
    let file = |p: &Path| p.is_file().then(|| gtk::IconPaintable::for_file(&gio::File::for_path(p), ICON, scale).upcast());
    if name.starts_with('/') {
        return file(Path::new(name));
    }
    let mut theme = gtk::IconTheme::for_display(&gdk::Display::default()?);
    if !folder.is_empty() && !name.contains('/') {
        let found = ["svg", "png"].iter().find_map(|e| file(&Path::new(folder).join(format!("{name}.{e}"))));
        if found.is_some() {
            return found;
        }
        // a theme of its own
        if !theme.has_icon(name) {
            theme = gtk::IconTheme::new();
            theme.add_search_path(folder);
        }
    }
    theme.has_icon(name).then(|| theme.lookup_icon(name, &[], ICON, scale, gtk::TextDirection::None, gtk::IconLookupFlags::empty()).upcast())
}

/// The picture that fits best of a(iiay): ARGB, the alpha byte first.
fn pixmap(v: &glib::Variant, size: i32) -> Option<gdk::Paintable> {
    if v.type_().as_str() != "a(iiay)" {
        return None;
    }
    let mut all: Vec<(i32, i32, glib::Variant)> = v.iter().filter_map(|p| Some((p.child_value(0).get()?, p.child_value(1).get()?, p.child_value(2)))).filter(|(w, h, _)| (1..=1024).contains(w) && (1..=1024).contains(h)).collect();
    all.sort_by_key(|(w, _, _)| *w);
    let i = all.iter().position(|(w, _, _)| *w >= size).or(all.len().checked_sub(1))?;
    let (w, h, data) = &all[i];
    let data = data.fixed_array::<u8>().ok()?;
    if data.len() < (w * h * 4) as usize {
        return None;
    }
    Some(gdk::MemoryTexture::new(*w, *h, gdk::MemoryFormat::A8r8g8b8, &glib::Bytes::from(&data[..(w * h * 4) as usize]), *w as usize * 4).upcast())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let a = |s| address(":1.5", s).map(|(n, p)| format!("{n} {p}"));
        assert_eq!(a("/org/ayatana/NotificationItem/x").unwrap(), ":1.5 /org/ayatana/NotificationItem/x");
        assert_eq!(a("org.kde.StatusNotifierItem-4-1").unwrap(), "org.kde.StatusNotifierItem-4-1 /StatusNotifierItem");
        assert_eq!(a(":1.9/a/b").unwrap(), ":1.9 /a/b");
        assert_eq!(a("").unwrap(), ":1.5 /StatusNotifierItem");
        assert!(a("what is this").is_none() && a("//").is_none());
    }

    #[test]
    fn menus() {
        type Node = (i32, HashMap<String, glib::Variant>, Vec<glib::Variant>);
        let node = |id: i32, p: &[(&str, glib::Variant)], c: Vec<Node>| -> Node { (id, p.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), c.into_iter().map(|n| n.to_variant()).collect()) };
        let root = node(0, &[("children-display", "submenu".to_variant())], vec![
            node(1, &[("label", "_Open".to_variant())], vec![]),
            node(2, &[("type", "separator".to_variant())], vec![]),
            node(3, &[("label", "Mute".to_variant()), ("toggle-type", "checkmark".to_variant()), ("toggle-state", 1i32.to_variant()), ("enabled", false.to_variant())], vec![]),
            node(4, &[("label", "Hidden".to_variant()), ("visible", false.to_variant())], vec![]),
            node(5, &[("label", "More".to_variant()), ("children-display", "submenu".to_variant())], vec![]),
            node(6, &[("label", "Status".to_variant()), ("children-display", "submenu".to_variant())], vec![node(7, &[("label", "Away".to_variant()), ("toggle-type", "radio".to_variant())], vec![])]),
        ]);
        let e = entry(&root.to_variant(), 0, &mut 100).unwrap();
        assert_eq!(e.children.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2, 3, 5, 6]);
        assert_eq!((e.children[2].check, e.children[2].enabled), (Some((false, true)), false));
        let mut empty = vec![];
        e.unfilled(&mut empty);
        assert_eq!(empty, [5]);
        let actions = gio::SimpleActionGroup::new();
        assert_eq!(model(&e.children, &actions, &Weak::new()).n_items(), 2);
        assert!(actions.has_action("i1") && !actions.is_action_enabled("i3") && actions.has_action("i7"));
        // no end, or no menu at all
        assert!(entry(&root.to_variant(), 0, &mut 2).unwrap().children.len() < 3);
        assert!(entry(&"x".to_variant(), 0, &mut 9).is_none());
    }

    #[test]
    fn pixmaps() {
        let p = |w: i32, h: i32, len: usize| (w, h, vec![9u8; len]);
        let width = |v: Vec<(i32, i32, Vec<u8>)>| pixmap(&v.to_variant(), 16).map(|t| t.intrinsic_width());
        assert_eq!(width(vec![p(32, 32, 4096), p(16, 16, 1024), p(64, 64, 16384)]), Some(16));
        assert_eq!(width(vec![p(8, 8, 256)]), Some(8));
        assert_eq!(width(vec![p(16, 16, 1000)]), None);
        assert_eq!(width(vec![p(-1, 16, 64), p(100_000, 100_000, 4)]), None);
        assert_eq!(width(vec![]), None);
    }
}
