//! What is in the quick settings and the top bar, and in which order: chosen
//! on the edit page of the quick settings, kept in
//! ~/.config/splash-shell/quick-settings, one name per line, a minus before
//! what is hidden.

use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// name, label, what it says below, shown at first
type Known = (&'static str, &'static str, &'static str, bool);

/// The quick settings from top to bottom.
pub const MENU: [Known; 8] = [
    ("media", "Media Player", "While something plays", true),
    ("volume", "Volume", "", true),
    ("microphone", "Microphone", "Always; otherwise while an app records", false),
    ("brightness", "Brightness", "", true),
    ("wifi", "Wi-Fi", "", true),
    ("do-not-disturb", "Do Not Disturb", "", true),
    ("tiling", "Tiling", "", true),
    ("notifications", "Notifications", "Here instead of next to the calendar", false),
];
/// The status icons; these keep their place.
pub const BAR: [Known; 4] = [
    ("bar-indicators", "App Indicators", "", true),
    ("bar-network", "Network", "", true),
    ("bar-volume", "Volume", "", true),
    ("bar-battery", "Battery", "", true),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub menu: Vec<(&'static str, bool)>,
    pub bar: Vec<(&'static str, bool)>,
}

impl Layout {
    fn parse(text: &str) -> Layout {
        let said: Vec<(&str, bool)> = text.lines().map(str::trim).map(|l| l.strip_prefix('-').map_or((l, true), |l| (l.trim(), false))).collect();
        let on = |k: &Known| said.iter().find(|(n, _)| *n == k.0).map_or(k.3, |(_, on)| *on);
        let mut menu: Vec<(&'static str, bool)> = Vec::new();
        for (name, _) in &said {
            if let Some(k) = MENU.iter().find(|k| k.0 == *name && !menu.iter().any(|m| m.0 == k.0)) {
                menu.push((k.0, on(k)));
            }
        }
        // new in this version: where it is at first
        for (i, k) in MENU.iter().enumerate() {
            if !menu.iter().any(|m| m.0 == k.0) {
                menu.insert(i.min(menu.len()), (k.0, on(k)));
            }
        }
        Layout { menu, bar: BAR.iter().map(|k| (k.0, on(k))).collect() }
    }

    fn write(&self) -> String {
        self.menu.iter().chain(&self.bar).map(|(n, on)| format!("{}{n}\n", if *on { "" } else { "-" })).collect()
    }

    pub fn shows(&self, name: &str) -> bool {
        self.menu.iter().chain(&self.bar).any(|(n, on)| *n == name && *on)
    }
}

fn file() -> PathBuf {
    glib::user_config_dir().join("splash-shell").join("quick-settings")
}

pub struct Editor {
    pub page: gtk::Box,
    pub back: gtk::Button,
    list: gtk::ListBox,
    pub layout: RefCell<Layout>,
    changed: RefCell<Option<Box<dyn Fn(&Layout)>>>,
}

impl Editor {
    pub fn new() -> Rc<Editor> {
        let back = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").css_classes(["flat", "circular"]).build();
        let reset = gtk::Button::builder().label("Reset").halign(gtk::Align::End).hexpand(true).css_classes(["glass"]).valign(gtk::Align::Center).build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.append(&back);
        head.append(&gtk::Label::builder().label("Edit").css_classes(["heading"]).build());
        head.append(&reset);
        let boxed = || gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
        let (list, bar) = (boxed(), boxed());
        let all = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let title = |t: &str| gtk::Label::builder().label(t).xalign(0.0).css_classes(["qs-group"]).build();
        all.append(&title("Quick Settings"));
        all.append(&list);
        all.append(&title("Top Bar"));
        all.append(&bar);
        let scroll = gtk::ScrolledWindow::builder().child(&all).hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).max_content_height(520).build();
        let page = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).css_classes(["quick-settings"]).build();
        page.append(&head);
        page.append(&scroll);
        let layout = Layout::parse(&std::fs::read_to_string(file()).unwrap_or_default());
        let e = Rc::new(Editor { page, back, list, layout: RefCell::new(layout), changed: RefCell::default() });
        e.fill(&bar);
        let weak = Rc::downgrade(&e);
        reset.connect_clicked(move |_| {
            if let Some(e) = weak.upgrade() {
                e.layout.replace(Layout::parse(""));
                e.fill(&bar);
                e.save();
            }
        });
        e
    }

    /// `f` now, and after every change.
    pub fn connect_changed(&self, f: impl Fn(&Layout) + 'static) {
        f(&self.layout.borrow());
        self.changed.replace(Some(Box::new(f)));
    }

    fn save(&self) {
        let l = self.layout.borrow().clone();
        let f = file();
        let r = f.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&f, l.write()));
        if let Err(e) = r {
            eprintln!("splash-shell: {}: {e}", f.display());
        }
        if let Some(c) = self.changed.borrow().as_ref() {
            c(&l);
        }
    }

    fn fill(self: &Rc<Self>, bar: &gtk::ListBox) {
        self.fill_menu();
        bar.remove_all();
        let l = self.layout.borrow().clone();
        for (k, (_, on)) in BAR.iter().zip(l.bar) {
            bar.append(&self.row(k, on));
        }
    }

    fn fill_menu(self: &Rc<Self>) {
        self.list.remove_all();
        let menu = self.layout.borrow().menu.clone();
        for (i, (name, on)) in menu.iter().enumerate() {
            let Some(k) = MENU.iter().find(|k| k.0 == *name) else { continue };
            let row = self.row(k, *on);
            for (icon, tip, to) in [("go-down-symbolic", "Move Down", i + 1), ("go-up-symbolic", "Move Up", i.wrapping_sub(1))] {
                let b = gtk::Button::builder().icon_name(icon).tooltip_text(tip).valign(gtk::Align::Center).css_classes(["flat", "qs-move"]).sensitive(to < menu.len()).build();
                let weak = Rc::downgrade(self);
                b.connect_clicked(move |_| {
                    let Some(e) = weak.upgrade() else { return };
                    e.layout.borrow_mut().menu.swap(i, to);
                    e.save();
                    // this button is one of those that go
                    glib::idle_add_local_once(move || e.fill_menu());
                });
                row.add_prefix(&b);
            }
            self.list.append(&row);
        }
    }

    fn row(self: &Rc<Self>, k: &'static Known, on: bool) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder().title(k.1).subtitle(k.2).active(on).build();
        let weak = Rc::downgrade(self);
        row.connect_active_notify(move |r| {
            let Some(e) = weak.upgrade() else { return };
            {
                let mut l = e.layout.borrow_mut();
                let Layout { menu, bar } = &mut *l;
                if let Some(x) = menu.iter_mut().chain(bar).find(|x| x.0 == k.0) {
                    x.1 = r.is_active();
                }
            }
            e.save();
        });
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let l = Layout::parse("");
        assert_eq!(l.menu.iter().map(|m| m.0).collect::<Vec<_>>(), MENU.map(|k| k.0));
        assert!(l.shows("media") && !l.shows("notifications") && l.shows("bar-volume") && !l.shows("nothing"));
        assert_eq!(Layout::parse(&l.write()), l);
        // an old or odd file: what it knows, in its order; the rest is added
        let l = Layout::parse("wifi\n-volume\nwifi\nwhat\n notifications \n-bar-network\n");
        assert_eq!(l.menu.len(), MENU.len());
        let at = |n| l.menu.iter().position(|m| m.0 == n).unwrap();
        assert!(at("wifi") < at("volume") && at("volume") < at("notifications"));
        assert!(!l.shows("volume") && l.shows("notifications") && !l.shows("bar-network"));
        assert_eq!(Layout::parse(&l.write()), l);
    }
}
