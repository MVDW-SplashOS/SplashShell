//! Notifications: the service apps send them to (org.freedesktop.Notifications,
//! version 1.2 of the specification), the banner under the top bar and the
//! list in the clock's menu (or the quick settings). Flatpak apps get here through
//! xdg-desktop-portal-gtk, GApplications through GLib.
//!
//! As in GNOME: one banner at a time, the others wait; it goes after a few
//! seconds (not under the pointer, and not when it is urgent) and stays in
//! the list until it is clicked or cleared. Do Not Disturb keeps banners
//! away, except urgent ones.

use crate::motion::Motion;
use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib, pango};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const XML: &str = r#"<node><interface name="org.freedesktop.Notifications">
<method name="Notify"><arg type="s" name="app_name" direction="in"/><arg type="u" name="replaces_id" direction="in"/><arg type="s" name="app_icon" direction="in"/><arg type="s" name="summary" direction="in"/><arg type="s" name="body" direction="in"/><arg type="as" name="actions" direction="in"/><arg type="a{sv}" name="hints" direction="in"/><arg type="i" name="expire_timeout" direction="in"/><arg type="u" name="id" direction="out"/></method>
<method name="CloseNotification"><arg type="u" name="id" direction="in"/></method>
<method name="GetCapabilities"><arg type="as" name="capabilities" direction="out"/></method>
<method name="GetServerInformation"><arg type="s" name="name" direction="out"/><arg type="s" name="vendor" direction="out"/><arg type="s" name="version" direction="out"/><arg type="s" name="spec_version" direction="out"/></method>
<signal name="NotificationClosed"><arg type="u" name="id"/><arg type="u" name="reason"/></signal>
<signal name="ActionInvoked"><arg type="u" name="id"/><arg type="s" name="action_key"/></signal>
<signal name="ActivationToken"><arg type="u" name="id"/><arg type="s" name="activation_token"/></signal>
</interface></node>"#;

/// Kept at most, in all and for one sender: a broken app must not fill the
/// memory.
const MOST: usize = 100;
const MOST_EACH: usize = 20;
const WAITING: usize = 5;
const BANNER: Duration = Duration::from_secs(5);
pub const WIDTH: i32 = 380;

/// Why one is gone, as the specification numbers it.
#[derive(Clone, Copy)]
enum Reason {
    Expired = 1,
    Dismissed = 2,
    Closed = 3,
}

#[derive(Clone)]
enum Picture {
    Texture(gdk::Texture),
    Icon(gio::Icon),
}

#[derive(Clone)]
struct Note {
    id: u32,
    sender: String,
    app: Option<gio::DesktopAppInfo>,
    app_name: String,
    summary: String,
    /// Pango markup
    body: String,
    /// key, label; without "default"
    actions: Vec<(String, String)>,
    clickable: bool,
    urgent: bool,
    /// not for the list
    transient: bool,
    /// stays after an action
    resident: bool,
    picture: Option<Picture>,
    time: i64,
}

type Changed = Box<dyn Fn(bool, bool)>;

pub struct Notifications {
    window: gtk::ApplicationWindow,
    motion: Motion,
    holder: gtk::Box,
    /// what goes into the clock's menu
    pub panel: gtk::Box,
    list: gtk::Box,
    pages: gtk::Stack,
    clear: gtk::Button,
    bus: RefCell<Option<gio::DBusConnection>>,
    /// oldest first
    notes: RefCell<Vec<Note>>,
    waiting: RefCell<VecDeque<u32>>,
    shown: Cell<Option<u32>>,
    timer: RefCell<Option<glib::SourceId>>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    last_id: Cell<u32>,
    unread: Cell<bool>,
    quiet: Cell<bool>,
    /// the overview is open: banners go over it
    overview: Cell<bool>,
    /// told (unread, quiet)
    changed: RefCell<Vec<Changed>>,
    quiet_switch: gtk::Switch,
    settings: gio::Settings,
}

impl Notifications {
    pub fn new(app: &adw::Application, monitor: &gdk::Monitor) -> Rc<Notifications> {
        let window = gtk::ApplicationWindow::new(app);
        window.add_css_class("notification-window");
        window.init_layer_shell();
        window.set_namespace(Some("splash-notification"));
        window.set_layer(Layer::Top);
        window.set_keyboard_mode(KeyboardMode::None);
        // below the top bar, in the middle
        window.set_anchor(Edge::Top, true);
        window.set_monitor(Some(monitor));
        window.set_hide_on_close(true);
        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let motion = Motion::new(&holder);
        window.set_child(Some(&motion));

        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).vexpand(true).build();
        let nothing = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).valign(gtk::Align::Center).css_classes(["dim-label"]).build();
        nothing.append(&gtk::Image::builder().icon_name("preferences-system-notifications-symbolic").pixel_size(48).build());
        nothing.append(&gtk::Label::new(Some("No Notifications")));
        let pages = gtk::Stack::builder().vexpand(true).build();
        pages.add_named(&nothing, Some("empty"));
        pages.add_named(&scroll, Some("list"));
        let settings = gio::Settings::new(SCHEMA);
        // where it was kept before
        if std::fs::remove_file(quiet_file()).is_ok() {
            let _ = settings.set_boolean(BANNERS, false);
        }
        let quiet = gtk::Switch::builder().valign(gtk::Align::Center).active(!settings.boolean(BANNERS)).build();
        let label = gtk::Label::builder().label("Do Not Disturb").mnemonic_widget(&quiet).build();
        let clear = gtk::Button::builder().label("Clear").halign(gtk::Align::End).hexpand(true).build();
        clear.add_css_class("glass");
        let foot = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        foot.append(&label);
        foot.append(&quiet);
        foot.append(&clear);
        let panel = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).width_request(WIDTH).height_request(400).css_classes(["notification-panel"]).build();
        panel.append(&pages);
        panel.append(&foot);

        let n = Rc::new(Notifications {
            window, motion, holder, panel, list, pages, clear, bus: RefCell::default(), notes: RefCell::default(), waiting: RefCell::default(), shown: Cell::default(), timer: RefCell::default(),
            animation: RefCell::default(), last_id: Cell::new(0), unread: Cell::new(false), quiet: Cell::new(quiet.is_active()), overview: Cell::new(false), changed: RefCell::default(), quiet_switch: quiet.clone(), settings: settings.clone(),
        });
        // Settings has the same switch
        let weak = Rc::downgrade(&n);
        settings.connect_changed(Some(BANNERS), move |s, _| {
            if let Some(n) = weak.upgrade() {
                n.quiet_switch.set_active(!s.boolean(BANNERS));
            }
        });
        let weak = Rc::downgrade(&n);
        quiet.connect_active_notify(move |s| {
            let Some(n) = weak.upgrade() else { return };
            n.quiet.set(s.is_active());
            if n.settings.boolean(BANNERS) == s.is_active() {
                if let Err(e) = n.settings.set_boolean(BANNERS, !s.is_active()) {
                    eprintln!("splash-shell: cannot save Do Not Disturb: {e}");
                }
            }
            n.tell();
        });
        let weak = Rc::downgrade(&n);
        n.clear.connect_clicked(move |_| {
            if let Some(n) = weak.upgrade() {
                let ids: Vec<u32> = n.notes.borrow().iter().map(|x| x.id).collect();
                ids.into_iter().for_each(|id| n.remove(id, Reason::Dismissed));
            }
        });
        // under the pointer it stays
        let pointer = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(&n);
        pointer.connect_enter(move |_, _, _| {
            if let Some(n) = weak.upgrade() {
                n.stop_timer();
            }
        });
        let weak = Rc::downgrade(&n);
        pointer.connect_leave(move |_| {
            if let Some(n) = weak.upgrade() {
                n.start_timer(Duration::from_secs(2));
            }
        });
        n.window.add_controller(pointer);
        n.fill_list();
        n.serve();
        n
    }

    pub fn set_monitor(&self, monitor: &gdk::Monitor) {
        self.window.set_monitor(Some(monitor));
    }

    /// `f(unread, quiet)`: now, and when it changes.
    pub fn connect_changed(&self, f: impl Fn(bool, bool) + 'static) {
        f(self.unread.get(), self.quiet.get());
        self.changed.borrow_mut().push(Box::new(f));
    }

    pub fn set_quiet(&self, on: bool) {
        self.quiet_switch.set_active(on);
    }

    /// The menu it is in opens: the list is what is there now.
    pub fn opened(self: &Rc<Self>) {
        self.unread.set(false);
        // the banner would be there twice
        if self.shown.get().is_some() {
            self.hide();
        }
        self.waiting.borrow_mut().clear();
        self.fill_list();
        self.tell();
    }

    fn tell(&self) {
        self.changed.borrow().iter().for_each(|f| f(self.unread.get(), self.quiet.get()));
    }

    // ---- the service ----

    fn serve(self: &Rc<Self>) {
        let info = gio::DBusNodeInfo::for_xml(XML).ok().and_then(|n| n.lookup_interface(NAME)).expect("the interface");
        let weak = Rc::downgrade(self);
        let lost = |_: gio::DBusConnection, _: &str| eprintln!("splash-shell: something else shows the notifications");
        gio::bus_own_name(
            gio::BusType::Session,
            NAME,
            gio::BusNameOwnerFlags::NONE,
            move |bus, _| {
                let w = weak.clone();
                let r = bus
                    .register_object(PATH, &info)
                    .method_call(move |_, sender, _, _, method, args, call| match w.upgrade() {
                        Some(n) => call.return_value(n.call(sender.unwrap_or_default(), method, &args).as_ref()),
                        None => call.return_dbus_error("org.freedesktop.DBus.Error.Failed", "the shell is going"),
                    })
                    .build();
                match (r, weak.upgrade()) {
                    (Ok(_), Some(n)) => {
                        n.bus.replace(Some(bus));
                    }
                    (Err(e), _) => eprintln!("splash-shell: no notifications: {e}"),
                    _ => {}
                }
            },
            |_, _| {},
            move |bus, name| match bus {
                Some(b) => lost(b, name),
                None => eprintln!("splash-shell: no session bus: no notifications"),
            },
        );
    }

    fn call(self: &Rc<Self>, sender: &str, method: &str, args: &glib::Variant) -> Option<glib::Variant> {
        match method {
            "Notify" => Some((self.notify(sender, args),).to_variant()),
            "CloseNotification" => {
                let id = args.child_value(0).get::<u32>().unwrap_or(0);
                // only one's own; and what was dismissed on another computer
                if self.notes.borrow().iter().any(|n| n.id == id && (n.sender == sender || self.is_link(sender))) {
                    self.remove(id, Reason::Closed);
                }
                None
            }
            "GetCapabilities" => Some((vec!["actions", "body", "body-markup", "icon-static", "persistence"],).to_variant()),
            "GetServerInformation" => Some(("splash-shell", "SplashOS", env!("CARGO_PKG_VERSION"), "1.2").to_variant()),
            _ => None,
        }
    }

    /// Whether that is splash-link, which has the notifications of the other
    /// computers of the account.
    fn is_link(&self, sender: &str) -> bool {
        let bus = self.bus.borrow().clone();
        let owner = bus.and_then(|b| b.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", Some(&("com.splashos.Link",).to_variant()), None, gio::DBusCallFlags::NONE, 1000, gio::Cancellable::NONE).ok());
        owner.and_then(|v| v.child_value(0).get::<String>()).is_some_and(|o| o == sender)
    }

    fn notify(self: &Rc<Self>, sender: &str, args: &glib::Variant) -> u32 {
        let text = |i: usize, most: usize| args.child_value(i).str().unwrap_or("").chars().take(most).collect::<String>();
        let replaces = args.child_value(1).get::<u32>().unwrap_or(0);
        let hints = glib::VariantDict::new(Some(&args.child_value(6)));
        let hint = |k: &str| hints.lookup_value(k, None);
        let flag = |k: &str| hint(k).is_some_and(|v| v.get::<bool>().unwrap_or(false));
        let app = hint("desktop-entry").and_then(|v| v.get::<String>()).and_then(|id| desktop_entry(&id));
        let allowed = app.as_ref().and_then(|a| a.id()).map_or(Allowed::All, |id| self.allowed(&id));
        let app_name = app.as_ref().map(|a| a.display_name().to_string()).unwrap_or_else(|| text(0, 60));
        // shown on another computer of the account first (SplashLink)
        let app_name = match hint("x-splash-link-from").and_then(|v| v.get::<String>()).filter(|_| self.is_link(sender)) {
            Some(from) => format!("{app_name} on {}", from.chars().take(60).collect::<String>()),
            None => app_name,
        };
        let actions: Vec<String> = args.child_value(5).get().unwrap_or_default();
        let pairs: Vec<(String, String)> = actions.chunks_exact(2).map(|p| (p[0].clone(), p[1].chars().take(40).collect())).collect();
        let replaced = self.notes.borrow().iter().position(|n| replaces != 0 && n.id == replaces && n.sender == sender);
        let id = if replaced.is_some() {
            replaces
        } else {
            // 0 is no id
            self.last_id.set(self.last_id.get().checked_add(1).unwrap_or(1));
            self.last_id.get()
        };
        if allowed == Allowed::Nothing {
            return id;
        }
        // in the order of the specification
        let picture = ["image-data", "image_data"]
            .iter()
            .find_map(|k| image_data(&hint(k)?).map(Picture::Texture))
            .or_else(|| ["image-path", "image_path"].iter().find_map(|k| icon(&hint(k)?.get::<String>()?)))
            .or_else(|| icon(&text(2, 4096)))
            .or_else(|| hint("icon_data").and_then(|v| image_data(&v)).map(Picture::Texture))
            .or_else(|| app.as_ref()?.icon().map(Picture::Icon));
        let note = Note {
            id,
            sender: sender.into(),
            app,
            app_name,
            summary: text(3, 200).replace('\n', " "),
            body: markup(text(4, 1000).trim()),
            clickable: pairs.iter().any(|(k, _)| k == "default"),
            actions: pairs.into_iter().filter(|(k, _)| k != "default").take(4).collect(),
            urgent: hint("urgency").and_then(|v| v.get::<u8>()) == Some(2),
            transient: flag("transient"),
            resident: flag("resident"),
            picture,
            time: glib::real_time() / 1_000_000,
        };
        let (urgent, transient) = (note.urgent, note.transient);
        // the same place in the list would hide that it is new
        if let Some(i) = replaced {
            self.notes.borrow_mut().remove(i);
        }
        self.notes.borrow_mut().push(note);
        self.limit(sender);
        if self.shown.get() == Some(id) {
            // new text in the banner that is there
            self.fill_banner(id);
            self.start_timer(BANNER);
        } else if ((!self.quiet.get() && allowed == Allowed::All) || urgent) && !self.panel.is_mapped() {
            let mut w = self.waiting.borrow_mut();
            w.retain(|x| *x != id);
            if urgent {
                w.push_front(id);
            } else if w.len() < WAITING {
                w.push_back(id);
            }
            drop(w);
            self.next();
        } else if transient {
            // neither shown nor kept
            self.remove(id, Reason::Expired);
            return id;
        }
        self.fill_list();
        if !self.panel.is_mapped() && !transient {
            self.unread.set(true);
        }
        self.tell();
        id
    }

    /// What Settings › Notifications says about an app. One that is new is
    /// written down, so that it is on that page (as GNOME does).
    fn allowed(&self, desktop_id: &str) -> Allowed {
        let id = munge(desktop_id);
        let mut known: Vec<String> = self.settings.strv("application-children").iter().map(|s| s.to_string()).collect();
        let app = gio::Settings::with_path(&format!("{SCHEMA}.application"), &format!("/org/gnome/desktop/notifications/application/{id}/"));
        if !known.contains(&id) {
            known.push(id);
            let _ = app.set_string("application-id", desktop_id);
            let _ = self.settings.set_strv("application-children", known);
        }
        match (app.boolean("enable"), app.boolean("show-banners")) {
            (false, _) => Allowed::Nothing,
            (_, false) => Allowed::List,
            _ => Allowed::All,
        }
    }

    /// The oldest go when there are too many.
    fn limit(self: &Rc<Self>, sender: &str) {
        let old: Vec<u32> = {
            let n = self.notes.borrow();
            let mine: Vec<u32> = n.iter().filter(|x| x.sender == sender).map(|x| x.id).collect();
            let mut old: Vec<u32> = mine[..mine.len().saturating_sub(MOST_EACH)].to_vec();
            old.extend(n[..n.len().saturating_sub(MOST)].iter().map(|x| x.id));
            old
        };
        old.into_iter().for_each(|id| self.remove(id, Reason::Expired));
    }

    /// To the app it is from, and to nobody else.
    fn signal(&self, sender: &str, name: &str, args: &glib::Variant) {
        if let Some(b) = self.bus.borrow().as_ref() {
            let _ = b.emit_signal(Some(sender), PATH, NAME, name, Some(args));
        }
    }

    fn remove(self: &Rc<Self>, id: u32, why: Reason) {
        let Some(i) = self.notes.borrow().iter().position(|n| n.id == id) else { return };
        let n = self.notes.borrow_mut().remove(i);
        self.signal(&n.sender, "NotificationClosed", &(id, why as u32).to_variant());
        self.waiting.borrow_mut().retain(|x| *x != id);
        if self.shown.get() == Some(id) {
            self.hide();
        }
        if self.notes.borrow().is_empty() {
            self.unread.set(false);
        }
        self.fill_list();
        self.tell();
    }

    /// A click: `key`, or on the notification itself.
    fn act(self: &Rc<Self>, id: u32, key: Option<&str>) {
        let Some(n) = self.notes.borrow().iter().find(|n| n.id == id).cloned() else { return };
        if key.is_some() || n.clickable {
            let context = WidgetExt::display(&self.window).app_launch_context();
            if let Some(token) = context.startup_notify_id(n.app.as_ref().map(|a| a.upcast_ref::<gio::AppInfo>()), &[]) {
                self.signal(&n.sender, "ActivationToken", &(id, token.as_str()).to_variant());
            }
            self.signal(&n.sender, "ActionInvoked", &(id, key.unwrap_or("default")).to_variant());
        } else if let Some(a) = &n.app {
            // it says nothing about clicking: go to the app
            crate::apps::show(a.upcast_ref());
        }
        if let Some(p) = self.panel.ancestor(gtk::Popover::static_type()).and_downcast::<gtk::Popover>() {
            p.popdown();
        }
        if !n.resident || key.is_none() {
            self.remove(id, Reason::Dismissed);
        }
    }

    // ---- the banner ----

    fn next(self: &Rc<Self>) {
        if self.shown.get().is_some() || self.panel.is_mapped() {
            return;
        }
        let Some(id) = self.waiting.borrow_mut().pop_front() else { return };
        if !self.fill_banner(id) {
            return self.next();
        }
        self.shown.set(Some(id));
        self.window.present();
        self.animate(true);
        self.start_timer(BANNER);
    }

    fn fill_banner(self: &Rc<Self>, id: u32) -> bool {
        let Some(n) = self.notes.borrow().iter().find(|n| n.id == id).cloned() else { return false };
        while let Some(c) = self.holder.first_child() {
            self.holder.remove(&c);
        }
        let card = self.card(&n);
        card.add_css_class("banner");
        card.set_width_request(WIDTH);
        // floats over windows: frosted like the menus
        card.add_css_class("frosted-glass");
        self.holder.append(&card);
        self.place(n.urgent);
        true
    }

    /// Over fullscreen windows only when it matters; always over the
    /// overview, whose search field is in the same place.
    fn place(&self, urgent: bool) {
        self.window.set_layer(if urgent || self.overview.get() { Layer::Overlay } else { Layer::Top });
    }

    pub fn set_overview(&self, open: bool) {
        self.overview.set(open);
        let urgent = self.notes.borrow().iter().any(|n| Some(n.id) == self.shown.get() && n.urgent);
        self.place(urgent);
    }

    fn animate(self: &Rc<Self>, show: bool) {
        if let Some(a) = self.animation.take() {
            a.pause();
        }
        let m = self.motion.clone();
        let target = adw::CallbackAnimationTarget::new(move |v| m.set(0.0, -24.0 * (1.0 - v as f32), 1.0, v));
        let a = adw::TimedAnimation::new(&self.window, if show { 0.0 } else { 1.0 }, if show { 1.0 } else { 0.0 }, if show { 220 } else { 160 }, target);
        a.set_easing(adw::Easing::EaseOutCubic);
        if !show {
            let weak = Rc::downgrade(self);
            a.connect_done(move |_| {
                if let Some(n) = weak.upgrade().filter(|n| n.shown.get().is_none()) {
                    n.window.set_visible(false);
                    n.next();
                }
            });
        }
        a.play();
        self.animation.replace(Some(a));
    }

    fn stop_timer(&self) {
        if let Some(t) = self.timer.take() {
            t.remove();
        }
    }

    fn start_timer(self: &Rc<Self>, after: Duration) {
        self.stop_timer();
        let Some(id) = self.shown.get() else { return };
        // an urgent one waits for an answer
        if self.notes.borrow().iter().any(|n| n.id == id && n.urgent) {
            return;
        }
        let weak = Rc::downgrade(self);
        let t = glib::timeout_add_local_once(after, move || {
            let Some(n) = weak.upgrade() else { return };
            n.timer.take();
            let transient = n.notes.borrow().iter().any(|x| x.id == id && x.transient);
            if transient { n.remove(id, Reason::Expired) } else { n.hide() }
        });
        self.timer.replace(Some(t));
    }

    fn hide(self: &Rc<Self>) {
        self.stop_timer();
        self.shown.set(None);
        self.animate(false);
    }

    // ---- the list ----

    fn fill_list(self: &Rc<Self>) {
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let notes: Vec<Note> = self.notes.borrow().iter().rev().filter(|n| !n.transient).cloned().collect();
        for n in &notes {
            self.list.append(&self.card(n));
        }
        self.pages.set_visible_child_name(if notes.is_empty() { "empty" } else { "list" });
        self.clear.set_sensitive(!notes.is_empty());
    }

    fn card(self: &Rc<Self>, n: &Note) -> gtk::Box {
        let (id, me): (u32, Weak<Notifications>) = (n.id, Rc::downgrade(self));
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if let Some(i) = n.app.as_ref().and_then(|a| a.icon()) {
            head.append(&gtk::Image::builder().gicon(&i).pixel_size(16).build());
        }
        head.append(&gtk::Label::builder().label(&n.app_name).ellipsize(pango::EllipsizeMode::End).css_classes(["caption-heading", "dim-label"]).build());
        head.append(&gtk::Label::builder().label(ago(n.time)).hexpand(true).xalign(0.0).css_classes(["caption", "dim-label"]).build());
        let close = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text("Dismiss").css_classes(["notification-close", "circular", "flat"]).build();
        let w = me.clone();
        close.connect_clicked(move |_| {
            if let Some(m) = w.upgrade() {
                m.remove(id, Reason::Dismissed);
            }
        });
        head.append(&close);

        let texts = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).hexpand(true).valign(gtk::Align::Center).build();
        let line = || gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(pango::WrapMode::WordChar).ellipsize(pango::EllipsizeMode::End).max_width_chars(1).hexpand(true);
        texts.append(&line().label(&n.summary).lines(2).css_classes(["heading"]).build());
        if !n.body.is_empty() {
            let l = line().lines(4).build();
            l.set_markup(&n.body);
            texts.append(&l);
        }
        let middle = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        if let Some(p) = &n.picture {
            let i = gtk::Image::builder().pixel_size(48).valign(gtk::Align::Start).build();
            match p {
                Picture::Texture(t) => i.set_paintable(Some(t)),
                Picture::Icon(g) => i.set_from_gicon(g),
            }
            middle.append(&i);
        }
        middle.append(&texts);
        let click = gtk::GestureClick::new();
        let w = me.clone();
        click.connect_released(move |g, _, x, y| {
            // not when the pointer left before the button went up
            if let (Some(m), Some(c)) = (w.upgrade(), g.widget()) {
                if c.contains(x, y) {
                    m.act(id, None);
                }
            }
        });
        middle.add_controller(click);

        let card = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).css_classes(["glass-card", "notification"]).build();
        card.append(&head);
        card.append(&middle);
        if !n.actions.is_empty() {
            let row = gtk::Box::builder().spacing(6).homogeneous(true).margin_top(4).build();
            for (key, label) in &n.actions {
                let l = gtk::Label::builder().label(label).ellipsize(pango::EllipsizeMode::End).build();
                let b = gtk::Button::builder().child(&l).css_classes(["glass"]).build();
                let (w, key) = (me.clone(), key.clone());
                b.connect_clicked(move |_| {
                    if let Some(m) = w.upgrade() {
                        m.act(id, Some(&key));
                    }
                });
                row.append(&b);
            }
            card.append(&row);
        }
        card
    }
}

const SCHEMA: &str = "org.gnome.desktop.notifications";
/// Off: Do Not Disturb is on.
const BANNERS: &str = "show-banners";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Allowed {
    All,
    /// in the list, without a banner
    List,
    Nothing,
}

/// "org.x.App.desktop" → "org-x-app", as GNOME names the settings of an app.
fn munge(desktop_id: &str) -> String {
    desktop_id.trim_end_matches(".desktop").to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// There, of an older version: Do Not Disturb is on.
fn quiet_file() -> PathBuf {
    glib::user_config_dir().join("splash-shell").join("do-not-disturb")
}

pub fn desktop_entry(id: &str) -> Option<gio::DesktopAppInfo> {
    // a name, not a path
    (!id.is_empty() && !id.contains('/')).then(|| gio::DesktopAppInfo::new(&format!("{}.desktop", id.trim_end_matches(".desktop")))).flatten()
}

/// The name of an icon, a path or a file: address.
fn icon(text: &str) -> Option<Picture> {
    let path = match text.strip_prefix("file:") {
        Some(_) => gio::File::for_uri(text).path()?,
        None if text.starts_with('/') => PathBuf::from(text),
        None if text.is_empty() => return None,
        None => return Some(Picture::Icon(gio::ThemedIcon::new(text).upcast())),
    };
    // now: browsers remove theirs soon. No devices, nothing huge.
    if !path.metadata().is_ok_and(|m| m.is_file() && m.len() < 8 << 20) {
        return None;
    }
    let (_, w, h) = gdk_pixbuf::Pixbuf::file_info(&path)?;
    if w as i64 * h as i64 > 4096 * 4096 {
        return None;
    }
    let p = gdk_pixbuf::Pixbuf::from_file_at_scale(&path, 96, 96, true).ok()?;
    Some(Picture::Texture(texture(p.width(), p.height(), p.rowstride(), p.has_alpha(), &p.read_pixel_bytes())?))
}

/// The picture in a hint: width, height, row stride, alpha, bits, channels,
/// pixels.
fn image_data(v: &glib::Variant) -> Option<gdk::Texture> {
    if v.type_().as_str() != "(iiibiiay)" {
        return None;
    }
    let n = |i| v.child_value(i).get::<i32>().unwrap_or(0);
    let alpha = v.child_value(3).get::<bool>()?;
    if n(4) != 8 || n(5) != if alpha { 4 } else { 3 } {
        return None;
    }
    texture(n(0), n(1), n(2), alpha, v.child_value(6).fixed_array::<u8>().ok()?)
}

fn texture(w: i32, h: i32, stride: i32, alpha: bool, pixels: &[u8]) -> Option<gdk::Texture> {
    let channels = if alpha { 4 } else { 3 };
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) || stride < w * channels {
        return None;
    }
    let (stride, row) = (stride as usize, (w * channels) as usize);
    // the last row may be without its padding
    if pixels.len() < stride.checked_mul(h as usize - 1)? + row {
        return None;
    }
    let mut data = pixels.to_vec();
    data.resize(stride * h as usize, 0);
    let f = if alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
    Some(gdk::MemoryTexture::new(w, h, f, &glib::Bytes::from_owned(data), stride).upcast())
}

/// The text of an app as safe Pango markup: <b>, <i> and <u> stay, links and
/// pictures go, and all else is text, as many apps do not escape what they
/// send.
fn markup(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(['<', '&', '>']) {
        out += &rest[..i];
        rest = &rest[i..];
        if rest.starts_with('&') {
            let entity = rest.find(';').filter(|e| *e <= 8).map(|e| &rest[..=e]).filter(|e| {
                let name = &e[1..e.len() - 1];
                ["amp", "lt", "gt", "quot", "apos"].contains(&name) || name.strip_prefix('#').is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) && d.parse::<u32>().ok().and_then(char::from_u32).is_some_and(|c| c >= ' '))
            });
            let e = entity.unwrap_or("&");
            out += if entity.is_some() { e } else { "&amp;" };
            rest = &rest[e.len()..];
            continue;
        }
        let tag = rest.strip_prefix('<').and_then(|t| t.find('>').map(|e| &t[..e]));
        let name = tag.map(|t| t.trim_matches('/').split_whitespace().next().unwrap_or("").to_ascii_lowercase());
        match (tag, name.as_deref()) {
            (Some(t), Some(n @ ("b" | "i" | "u"))) => {
                out += &if t.starts_with('/') { format!("</{n}>") } else { format!("<{n}>") };
                rest = &rest[t.len() + 2..];
            }
            (Some(t), Some("br")) => {
                out.push('\n');
                rest = &rest[t.len() + 2..];
            }
            (Some(t), Some("a" | "img" | "p" | "span" | "font")) => rest = &rest[t.len() + 2..],
            _ => {
                out += if rest.starts_with('<') { "&lt;" } else { "&gt;" };
                rest = &rest[1..];
            }
        }
    }
    out += rest;
    // tags that do not match up: without any
    match pango::parse_markup(&out, '\0') {
        Ok(_) => out,
        Err(_) => glib::markup_escape_text(text).into(),
    }
}

fn ago(unix: i64) -> String {
    let s = glib::real_time() / 1_000_000 - unix;
    match s {
        ..60 => "Just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        _ => glib::DateTime::from_unix_local(unix).and_then(|t| t.format(if s < 72_000 { "%H:%M" } else { "%b %-d  %H:%M" })).map(Into::into).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_of_apps() {
        for (text, want) in [
            ("plain", "plain"),
            ("<b>bold</b> &amp; <I>it</I>", "<b>bold</b> &amp; <i>it</i>"),
            ("fish & chips < 5 > 2", "fish &amp; chips &lt; 5 &gt; 2"),
            ("<a href=\"http://x\">link</a><img src='y' alt='z'/>!", "link!"),
            ("one<br/>two", "one\ntwo"),
            ("<script>x</script>", "&lt;script&gt;x&lt;/script&gt;"),
            // not closed
            ("<b>oops", "&lt;b&gt;oops"),
            ("a &unknown; &#39; &#1; é<", "a &amp;unknown; &#39; &amp;#1; é&lt;"),
        ] {
            assert_eq!(markup(text), want, "{text}");
        }
    }

    #[test]
    fn pictures_in_hints() {
        // checked before any of it is used: what it says may be nonsense
        for (w, h, stride, len, ok) in [(2, 2, 8, 16, true), (2, 2, 12, 20, true), (2, 2, 8, 15, false), (2, 2, 4, 16, false), (0, 2, 8, 16, false), (-1, 2, 8, 16, false), (5000, 1, 20000, 20000, false), (1, 4096, i32::MAX, 16, false)] {
            assert_eq!(texture(w, h, stride, true, &vec![0; len]).is_some(), ok, "{w}x{h} {stride} {len}");
        }
        let v = (2i32, 1i32, 6i32, false, 8i32, 3i32, vec![1u8; 6]).to_variant();
        assert_eq!(image_data(&v).map(|t| t.width()), Some(2));
        assert!(image_data(&"x".to_variant()).is_none());
    }

    #[test]
    fn names() {
        assert!(desktop_entry("../../x").is_none() && desktop_entry("").is_none());
        assert_eq!(munge("org.gnome.Maps_2.desktop"), "org-gnome-maps-2");
        assert!(icon("").is_none() && icon("/dev/zero").is_none() && icon("file:///nowhere.png").is_none());
        assert!(matches!(icon("mail-unread"), Some(Picture::Icon(_))));
        assert_eq!(ago(glib::real_time() / 1_000_000 - 125), "2 min ago");
    }
}
