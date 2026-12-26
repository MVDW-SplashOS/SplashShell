//! Files in the search of the overview: pictures and films as small pictures,
//! the rest as a list. `splash-search` finds them, also by what is in them.

use gtk::prelude::*;
use gtk::{gio, glib, pango};
use splash_search_client::{Answer, Found, Kind, Search, Why};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// How many are shown.
const PICTURES: usize = 12;
const FILES: usize = 8;
/// Letters that come right after each other are one question.
const TYPING: Duration = Duration::from_millis(90);
/// The program stays for the next search.
const REST: Duration = Duration::from_secs(60);
/// The size of a small picture.
const WIDE: i32 = 176;
const HIGH: i32 = 124;

pub struct Hooks {
    /// something was opened
    pub done: Box<dyn Fn()>,
    /// a right click on it
    pub menu: Box<dyn Fn(&gtk::Widget, &Path)>,
    /// before what is shown is thrown away
    pub closing: Box<dyn Fn()>,
}

type Small = (PathBuf, Option<u64>);

pub struct Files {
    pub widget: gtk::Box,
    seen: gtk::Box,
    pictures: gtk::FlowBox,
    named: gtk::Box,
    files: gtk::Box,
    /// what else it is for, when what was typed looks like a mistake
    meant: gtk::Label,
    /// nothing was found, or not everything was looked at yet
    says: gtk::Box,
    says_title: gtk::Label,
    says_more: gtk::Label,
    /// what was asked last
    asked: RefCell<String>,
    /// some app was found
    apps: Cell<bool>,
    /// all is said about the question
    over: Cell<bool>,
    scanning: Cell<bool>,
    /// what is shown is about what was typed last
    fresh: Cell<bool>,
    /// Enter was pressed before there was an answer
    enter: Cell<bool>,
    search: RefCell<Option<Search>>,
    /// the question whose answer is waited for
    n: Cell<Option<u64>>,
    typing: RefCell<Option<glib::SourceId>>,
    rest: RefCell<Option<glib::SourceId>>,
    /// small pictures that are not there yet, and how they were asked for
    waiting: RefCell<HashMap<Small, (gtk::Picture, (PathBuf, Option<f64>))>>,
    shown: RefCell<Vec<Found>>,
    hooks: RefCell<Option<Hooks>>,
}

thread_local! {
    /// where the answers go: they come from another thread
    static HERE: RefCell<Weak<Files>> = const { RefCell::new(Weak::new()) };
}

pub fn available() -> bool {
    splash_search_client::available()
}

fn stop(t: &RefCell<Option<glib::SourceId>>) {
    if let Some(t) = t.take() {
        t.remove();
    }
}

fn millis(at: Option<f64>) -> Option<u64> {
    at.map(|a| (a.max(0.0) * 1000.0).round() as u64)
}

fn is_picture(f: &Found) -> bool {
    matches!(f.kind, Kind::Picture | Kind::Film)
}

/// 75.2 is 1:15
fn clock(at: f64) -> String {
    let s = at.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// The folder it is in, as people say it.
fn place(p: &Path) -> String {
    let dir = p.parent().unwrap_or(p);
    match dir.strip_prefix(glib::home_dir()) {
        Ok(d) if d.as_os_str().is_empty() => "Home".into(),
        Ok(d) => d.display().to_string().replace('/', " › "),
        Err(_) => dir.display().to_string(),
    }
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

/// In its app; a film at that moment.
pub fn open(f: &Found) {
    let file = gio::File::for_path(&f.path);
    let ctx = gtk::gdk::Display::default().map(|d| d.app_launch_context());
    let moment = f.at.filter(|_| f.kind == Kind::Film);
    if let Some(at) = moment {
        let kind = gio::content_type_guess(Some(&f.path), &[]).0;
        let media = gio::AppInfo::default_for_type(&kind, false).and_then(|a| a.id()).is_some_and(|id| id == "com.splashos.Media.desktop");
        if media && std::process::Command::new("splash-media").arg(format!("--at={at}")).arg(&f.path).spawn().map(|mut c| std::thread::spawn(move || c.wait())).is_ok() {
            return;
        }
    }
    if let Err(e) = gio::AppInfo::launch_default_for_uri(&file.uri(), ctx.as_ref()) {
        eprintln!("splash-shell: cannot open {}: {e}", f.path.display());
    }
}

fn part(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let l = gtk::Label::builder().label(title).xalign(0.0).css_classes(["heading", "found-title"]).build();
    b.append(&l);
    b.append(child);
    b.set_visible(false);
    b
}

impl Files {
    pub fn new() -> Rc<Files> {
        let pictures = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).homogeneous(true).max_children_per_line(6).row_spacing(10).column_spacing(10).build();
        let files = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let (seen, named) = (part("Pictures and Videos", &pictures), part("Files", &files));
        let widget = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(24).halign(gtk::Align::Center).width_request(840).css_classes(["found"]).build();
        let meant = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).visible(false).css_classes(["found-place", "found-title"]).build();
        widget.append(&meant);
        widget.append(&seen);
        widget.append(&named);
        let says_title = gtk::Label::builder().label("No Results").css_classes(["title-2"]).build();
        let says_more = gtk::Label::builder().label("Still looking through your files. More may be found later.").css_classes(["found-place"]).build();
        let says = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).halign(gtk::Align::Center).visible(false).build();
        says.append(&says_title);
        says.append(&says_more);
        widget.append(&says);
        let this = Rc::new(Files {
            widget,
            seen,
            pictures,
            named,
            files,
            meant,
            says,
            says_title,
            says_more,
            asked: RefCell::default(),
            apps: Cell::new(false),
            over: Cell::new(false),
            scanning: Cell::new(false),
            fresh: Cell::new(false),
            enter: Cell::new(false),
            search: RefCell::default(),
            n: Cell::default(),
            typing: RefCell::default(),
            rest: RefCell::default(),
            waiting: RefCell::default(),
            shown: RefCell::default(),
            hooks: RefCell::default(),
        });
        HERE.set(Rc::downgrade(&this));
        this
    }

    pub fn set_hooks(&self, hooks: Hooks) {
        self.hooks.replace(Some(hooks));
    }

    /// What was typed so far, and whether an app was found by it. Empty:
    /// nothing is looked for.
    pub fn ask(self: &Rc<Self>, q: &str, apps: bool) {
        let q = q.trim();
        if !q.is_empty() && *self.asked.borrow() == q {
            // (Enter was faster than the search field)
            self.apps.set(apps);
            self.tell();
            return;
        }
        self.asked.replace(q.into());
        stop(&self.typing);
        self.n.set(None);
        self.enter.set(false);
        self.over.set(false);
        self.fresh.set(false);
        self.apps.set(apps);
        let q = q.to_string();
        if q.is_empty() {
            self.show(vec![]);
            self.meant.set_visible(false);
            self.tell();
            stop(&self.rest);
            let weak = Rc::downgrade(self);
            let rest = glib::timeout_add_local_once(REST, move || {
                if let Some(t) = weak.upgrade() {
                    t.rest.take();
                    t.search.take();
                }
            });
            self.rest.replace(Some(rest));
            return;
        }
        stop(&self.rest);
        // (it gets ready while the word is typed)
        self.start();
        let weak = Rc::downgrade(self);
        let typing = glib::timeout_add_local_once(TYPING, move || {
            let Some(t) = weak.upgrade() else { return };
            t.typing.take();
            let ask = || t.search.borrow_mut().as_mut().and_then(|s| s.ask(&q, None, 60));
            let n = ask().or_else(|| {
                // the program is gone: a new one
                t.search.take();
                t.start();
                ask()
            });
            t.n.set(n);
            if n.is_none() {
                t.search.take();
                t.show(vec![]);
                t.meant.set_visible(false);
                t.finish(false);
            }
        });
        self.typing.replace(Some(typing));
    }

    fn start(&self) {
        if self.search.borrow().is_none() && available() {
            self.search.replace(Search::start(|a| {
                glib::idle_add_once(move || {
                    if let Some(t) = HERE.with_borrow(|h| h.upgrade()) {
                        t.answer(a);
                    }
                });
            }));
        }
    }

    /// The last answer is there.
    fn finish(&self, scanning: bool) {
        self.over.set(true);
        self.scanning.set(scanning);
        self.enter.set(false);
        self.tell();
    }

    /// What there is to say about what was found.
    fn tell(&self) {
        let none = self.shown.borrow().is_empty();
        if self.over.get() {
            self.says_title.set_visible(none);
            self.says_more.set_visible(self.scanning.get());
            self.says.set_visible(if none { !self.apps.get() } else { self.scanning.get() });
        } else if self.apps.get() || !none || self.n.get().is_none() && self.typing.borrow().is_none() {
            // (else it stays until there is an answer: no flicker)
            self.says.set_visible(false);
        }
    }

    fn answer(self: &Rc<Self>, a: Answer) {
        match a {
            // (of the question before: out of date)
            Answer::Found { n, found, last, scanning, meant } if self.n.get() == Some(n) => {
                // nothing by its name, but what can be seen is still looked
                // at: no emptiness in between
                if !found.is_empty() || last {
                    self.show(found);
                    if let Some(m) = &meant {
                        self.meant.set_label(&format!("Including results for “{m}”"));
                    }
                    self.meant.set_visible(meant.is_some());
                    if self.enter.take() {
                        self.open_first();
                    }
                }
                if last {
                    self.finish(scanning);
                }
            }
            Answer::Found { .. } => {}
            Answer::Small { path, at, is } => {
                let Some((p, _)) = self.waiting.borrow_mut().remove(&(path, millis(at))) else { return };
                if let Some(is) = is {
                    p.set_file(Some(&gio::File::for_path(is)));
                    p.add_css_class("there");
                }
            }
        }
    }

    /// Opens the best one, as soon as there is an answer to what was typed
    /// last: what is still shown can be that of the letters before, and the
    /// search field tells of new ones a little later.
    pub fn enter(self: &Rc<Self>, q: &str) {
        self.ask(q, false);
        self.open_first();
    }

    fn open_first(self: &Rc<Self>) {
        if !self.fresh.get() {
            self.enter.set(!self.over.get());
            return;
        }
        let first = self.shown.borrow().first().cloned();
        if let Some(f) = first {
            open(&f);
            self.done();
        }
    }

    fn show(self: &Rc<Self>, found: Vec<Found>) {
        self.fresh.set(true);
        let mut pictures: Vec<Found> = vec![];
        let mut files: Vec<Found> = vec![];
        for f in found {
            let (to, most) = if is_picture(&f) { (&mut pictures, PICTURES) } else { (&mut files, FILES) };
            if to.len() < most {
                to.push(f);
            }
        }
        // (a name or words say more than a likeness)
        let sure = |f: &[Found]| f.first().is_some_and(|f| f.why != Why::Seen);
        let first = if sure(&files) && !sure(&pictures) { [&files, &pictures] } else { [&pictures, &files] };
        let now: Vec<Found> = first.into_iter().flatten().cloned().collect();
        if *self.shown.borrow() == now {
            // the question made it forget the small pictures that are not
            // there yet
            if let Some(s) = &mut *self.search.borrow_mut() {
                for (path, at) in self.waiting.borrow().values().map(|w| &w.1) {
                    s.small(path, *at);
                }
            }
            return;
        }
        if let Some(h) = &*self.hooks.borrow() {
            (h.closing)();
        }
        self.pictures.remove_all();
        while let Some(c) = self.files.first_child() {
            self.files.remove(&c);
        }
        self.waiting.borrow_mut().clear();
        for f in &pictures {
            self.pictures.append(&self.tile(f));
        }
        for f in &files {
            self.files.append(&self.row(f));
        }
        self.pictures.set_max_children_per_line((pictures.len() as u32).clamp(1, 6));
        self.pictures.set_halign(if pictures.len() < 6 { gtk::Align::Start } else { gtk::Align::Fill });
        self.seen.set_visible(!pictures.is_empty());
        self.named.set_visible(!files.is_empty());
        self.shown.replace(now);
        self.tell();
    }

    fn button(self: &Rc<Self>, f: &Found, child: &impl IsA<gtk::Widget>, class: &str) -> gtk::Button {
        let b = gtk::Button::builder().child(child).css_classes([class]).tooltip_text(format!("{}\n{}", name(&f.path), place(&f.path))).build();
        b.update_property(&[gtk::accessible::Property::Label(&name(&f.path))]);
        let (weak, one) = (Rc::downgrade(self), f.clone());
        b.connect_clicked(move |_| {
            open(&one);
            if let Some(t) = weak.upgrade() {
                t.done();
            }
        });
        let right = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        let (weak, path) = (Rc::downgrade(self), f.path.clone());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let (Some(t), Some(w)) = (weak.upgrade(), g.widget()) {
                if let Some(h) = &*t.hooks.borrow() {
                    (h.menu)(&w, &path);
                }
            }
        });
        b.add_controller(right);
        b
    }

    fn done(&self) {
        if let Some(h) = &*self.hooks.borrow() {
            (h.done)();
        }
    }

    fn tile(self: &Rc<Self>, f: &Found) -> gtk::Button {
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Cover).can_shrink(true).css_classes(["found-picture"]).overflow(gtk::Overflow::Hidden).build();
        // (over an empty one: it would ask for the room its picture has)
        let room = gtk::Box::builder().width_request(WIDE).height_request(HIGH).build();
        let over = gtk::Overlay::builder().child(&room).halign(gtk::Align::Center).build();
        over.add_overlay(&picture);
        if f.kind == Kind::Film {
            let says = gtk::Box::builder().spacing(4).halign(gtk::Align::End).valign(gtk::Align::End).css_classes(["found-moment"]).build();
            says.append(&gtk::Image::builder().icon_name("media-playback-start-symbolic").pixel_size(12).build());
            if let Some(at) = f.at {
                says.append(&gtk::Label::builder().label(clock(at)).css_classes(["caption", "numeric"]).build());
            }
            over.add_overlay(&says);
        }
        let label = gtk::Label::builder().label(name(&f.path)).ellipsize(pango::EllipsizeMode::Middle).max_width_chars(16).css_classes(["caption"]).build();
        let all = gtk::Box::new(gtk::Orientation::Vertical, 6);
        all.append(&over);
        all.append(&label);
        self.waiting.borrow_mut().insert((f.path.clone(), millis(f.at)), (picture, (f.path.clone(), f.at)));
        if let Some(s) = &mut *self.search.borrow_mut() {
            s.small(&f.path, f.at);
        }
        self.button(f, &all, "found-tile")
    }

    fn row(self: &Rc<Self>, f: &Found) -> gtk::Button {
        let icon = if f.kind == Kind::Folder { gio::ThemedIcon::new("folder").upcast() } else { gio::content_type_get_icon(&gio::content_type_guess(Some(&f.path), &[]).0) };
        let image = gtk::Image::builder().gicon(&icon).pixel_size(32).build();
        let label = |t: &str, class: Vec<&str>| gtk::Label::builder().label(t).xalign(0.0).ellipsize(pango::EllipsizeMode::End).css_classes(class).build();
        let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).hexpand(true).build();
        text.append(&label(&name(&f.path), vec![]));
        let says = if f.text.is_empty() { place(&f.path) } else { format!("{}  ·  {}", place(&f.path), f.text) };
        text.append(&label(&says, vec!["caption", "found-place"]));
        let all = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        all.append(&image);
        all.append(&text);
        self.button(f, &all, "found-row")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_and_places() {
        assert_eq!((clock(75.9), clock(3.0), clock(3725.0)), ("1:15".into(), "0:03".into(), "1:02:05".into()));
        assert_eq!(place(&glib::home_dir().join("a/b/c.txt")), "a › b");
        assert_eq!(place(&glib::home_dir().join("c.txt")), "Home");
        assert_eq!(place(Path::new("/mnt/x/c.txt")), "/mnt/x");
    }
}
