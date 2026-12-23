//! Widgets on the desktop: what an app draws with its script's `widget`
//! function (iconscript.rs), on a grid over the wallpaper of the primary
//! monitor.
//!
//! The right button on the desktop adds one; on a widget it changes the
//! size, what it may know, or removes it. Drag to move. A press does the
//! action the script put there, or else opens the app. Which ones there are
//! is kept in ~/.config/splash-shell/widgets, one per line:
//! `<desktop id> <size> <column> <row>`.

use crate::iconscript::{self, Action, Surface};
use crate::liveicon::{self, Actions};
use crate::{apps, sources};
use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// One cell of the grid, and the space between two.
const CELL: i32 = 160;
const GAP: i32 = 16;
/// Around the grid; at the top also the bar.
const MARGIN: i32 = 24;
const BAR: i32 = 32;
/// How large they are in the window to add one.
const PREVIEW: f64 = 0.7;
/// A press that moves further than this is a drag.
const DRAG: f64 = 8.0;

const fn surface(size: &'static str, cols: i32, rows: i32) -> Surface {
    Surface { name: "desktop", size, width: cols * (CELL + GAP) - GAP, height: rows * (CELL + GAP) - GAP }
}

pub const SIZES: [Surface; 3] = [surface("small", 1, 1), surface("medium", 2, 1), surface("large", 2, 2)];

pub fn size(name: &str) -> Option<Surface> {
    SIZES.into_iter().find(|s| s.size == name)
}

#[derive(Clone, Debug, PartialEq)]
struct Placed {
    /// the desktop file, without .desktop
    app: String,
    surface: Surface,
    col: i32,
    row: i32,
}

impl Placed {
    fn cols(&self) -> i32 {
        (self.surface.width + GAP) / (CELL + GAP)
    }

    fn rows(&self) -> i32 {
        (self.surface.height + GAP) / (CELL + GAP)
    }

    fn overlaps(&self, o: &Placed) -> bool {
        self.col < o.col + o.cols() && o.col < self.col + self.cols() && self.row < o.row + o.rows() && o.row < self.row + self.rows()
    }

    /// In the grid, and on none of `others`?
    fn fits<'a>(&self, (cols, rows): (i32, i32), mut others: impl Iterator<Item = &'a Placed>) -> bool {
        self.col >= 0 && self.row >= 0 && self.col + self.cols() <= cols && self.row + self.rows() <= rows && !others.any(|o| self.overlaps(o))
    }

    fn position(&self) -> (f64, f64) {
        ((MARGIN + self.col * (CELL + GAP)) as f64, (BAR + MARGIN + self.row * (CELL + GAP)) as f64)
    }
}

/// Columns and rows on a screen.
fn grid(w: i32, h: i32) -> (i32, i32) {
    ((w - 2 * MARGIN + GAP) / (CELL + GAP), (h - BAR - 2 * MARGIN + GAP) / (CELL + GAP))
}

/// The cell of something whose corner is at `x`,`y`.
fn cell(x: f64, y: f64) -> (i32, i32) {
    let at = |v: f64, from: i32| ((v - from as f64) / (CELL + GAP) as f64).round() as i32;
    (at(x, MARGIN), at(y, BAR + MARGIN))
}

/// The first free place, column by column.
fn free(app: &str, surface: Surface, (cols, rows): (i32, i32), others: &[Placed]) -> Option<Placed> {
    (0..cols).flat_map(|col| (0..rows).map(move |row| Placed { app: app.into(), surface, col, row })).find(|p| p.fits((cols, rows), others.iter()))
}

fn parse(text: &str) -> Vec<Placed> {
    let line = |l: &str| {
        let mut w = l.split_whitespace();
        Some(Placed { app: w.next()?.into(), surface: size(w.next()?)?, col: w.next()?.parse().ok().filter(|n| (0..1000).contains(n))?, row: w.next()?.parse().ok().filter(|n| (0..1000).contains(n))? })
    };
    text.lines().filter_map(line).collect()
}

fn write(placed: &[Placed]) -> String {
    placed.iter().map(|p| format!("{} {} {} {}\n", p.app, p.surface.size, p.col, p.row)).collect()
}

fn file() -> PathBuf {
    glib::user_config_dir().join("splash-shell").join("widgets")
}

pub fn save(file: &Path, text: &str) {
    let dir = file.parent().expect("a directory");
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(file, text)) {
        eprintln!("splash-shell: cannot save {}: {e}", file.display());
    }
}

fn desktop(app: &str) -> Option<gio::DesktopAppInfo> {
    gio::DesktopAppInfo::new(&format!("{app}.desktop"))
}

struct Shown {
    placed: Placed,
    widget: gtk::Overlay,
    actions: Actions,
}

pub struct Widgets {
    app: adw::Application,
    layer: gtk::Fixed,
    screen: Cell<(i32, i32)>,
    /// also those that cannot be shown now: their app is gone, or the
    /// screen is too small
    placed: RefCell<Vec<Placed>>,
    shown: RefCell<Vec<Shown>>,
    /// behind a window that fills the screen; the compositor would go on
    /// asking for frames
    covered: Rc<Cell<bool>>,
    menu: RefCell<Option<gtk::PopoverMenu>>,
    chooser: RefCell<Option<adw::Window>>,
    _apps: gio::AppInfoMonitor,
}

impl Widgets {
    pub fn new(app: &adw::Application) -> Rc<Widgets> {
        let this = Rc::new(Widgets {
            app: app.clone(),
            layer: gtk::Fixed::new(),
            screen: Cell::new((0, 0)),
            placed: RefCell::new(parse(&std::fs::read_to_string(file()).unwrap_or_default())),
            shown: RefCell::default(),
            covered: Rc::default(),
            menu: RefCell::default(),
            chooser: RefCell::default(),
            _apps: gio::AppInfoMonitor::get(),
        });
        let weak = Rc::downgrade(&this);
        this._apps.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.show();
            }
        });
        this.follow_pointer();
        this
    }

    /// Lie on `over`, the background of a screen of this size.
    pub fn attach(self: &Rc<Self>, over: &gtk::Overlay, w: i32, h: i32) {
        if self.layer.parent().as_ref() != Some(over.upcast_ref()) {
            self.close_menu();
            if let Some(old) = self.layer.parent().and_downcast::<gtk::Overlay>() {
                old.remove_overlay(&self.layer);
            }
            over.add_overlay(&self.layer);
        }
        if self.screen.replace((w, h)) != (w, h) {
            self.show();
        }
    }

    /// For the overview without the plugin, which is drawn by the
    /// background.
    pub fn set_opacity(&self, opacity: f64) {
        self.layer.set_opacity(opacity);
        self.layer.set_can_target(opacity == 1.0);
    }

    pub fn set_covered(&self, covered: bool) {
        self.covered.set(covered);
    }

    fn grid(&self) -> (i32, i32) {
        let (w, h) = self.screen.get();
        grid(w, h)
    }

    /// Build all of them again.
    fn show(self: &Rc<Self>) {
        self.close_menu();
        for s in self.shown.take() {
            self.layer.remove(&s.widget);
        }
        let mut shown: Vec<Shown> = Vec::new();
        for placed in self.placed.borrow().iter() {
            // from a larger screen: where there is room, for now
            let mut placed = placed.clone();
            let others: Vec<Placed> = shown.iter().map(|s| s.placed.clone()).collect();
            if !placed.fits(self.grid(), others.iter()) {
                let Some(p) = free(&placed.app, placed.surface, self.grid(), &others) else { continue };
                placed = p;
            }
            let Some(app) = desktop(&placed.app) else { continue };
            let Some(source) = iconscript::find(&app) else { continue };
            let (widget, actions) = liveicon::app_widget(&app, source, placed.surface, 1.0, self.covered.clone());
            let (x, y) = placed.position();
            self.layer.put(&widget, x, y);
            shown.push(Shown { placed, widget, actions });
        }
        self.shown.replace(shown);
    }

    /// All that is shown is where it is kept from now on.
    fn change(self: &Rc<Self>, f: impl FnOnce(&mut Vec<Placed>)) {
        {
            let mut placed = self.placed.borrow_mut();
            f(&mut placed);
            save(&file(), &write(&placed));
        }
        self.show();
    }

    fn at(&self, x: f64, y: f64) -> Option<usize> {
        self.shown.borrow().iter().position(|s| s.widget.compute_bounds(&self.layer).is_some_and(|b| b.contains_point(&graphene::Point::new(x as f32, y as f32))))
    }

    /// The index in `placed` of one that is shown.
    fn kept(&self, shown: &Placed) -> Option<usize> {
        let placed = self.placed.borrow();
        placed.iter().position(|p| p == shown).or_else(|| placed.iter().position(|p| p.app == shown.app && p.surface == shown.surface))
    }

    // ---- pointer --------------------------------------------------------------

    fn follow_pointer(self: &Rc<Self>) {
        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let weak = Rc::downgrade(self);
        right.connect_pressed(move |g, _, x, y| {
            if let Some(this) = weak.upgrade() {
                g.set_state(gtk::EventSequenceState::Claimed);
                this.open_menu(x, y);
            }
        });
        self.layer.add_controller(right);

        // the widget that is held, and did it move?
        let held: Rc<RefCell<Option<(Placed, gtk::Overlay, bool)>>> = Rc::default();
        let drag = gtk::GestureDrag::new();
        let (weak, h) = (Rc::downgrade(self), held.clone());
        drag.connect_drag_begin(move |_, x, y| {
            let Some(this) = weak.upgrade() else { return };
            h.replace(this.at(x, y).map(|i| {
                let s = &this.shown.borrow()[i];
                (s.placed.clone(), s.widget.clone(), false)
            }));
        });
        let (weak, h) = (Rc::downgrade(self), held.clone());
        drag.connect_drag_update(move |_, dx, dy| {
            let (Some(this), Some((placed, widget, moved))) = (weak.upgrade(), &mut *h.borrow_mut()) else { return };
            // rebuilt in the meantime
            if widget.parent().is_none() {
                return;
            }
            if !*moved && dx.hypot(dy) > DRAG {
                *moved = true;
                widget.add_css_class("held");
            }
            if *moved {
                let (x, y) = placed.position();
                this.layer.move_(widget, x + dx, y + dy);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |g, dx, dy| {
            let Some(this) = weak.upgrade() else { return };
            let Some((placed, widget, moved)) = held.take().filter(|(_, w, _)| w.parent().is_some()) else { return };
            if moved {
                let (x, y) = placed.position();
                this.drop_at(&placed, cell(x + dx, y + dy));
            } else if let Some((x, y)) = g.start_point() {
                let Some(p) = this.layer.compute_point(&widget, &graphene::Point::new(x as f32, y as f32)) else { return };
                this.press(&placed, p.x() as f64, p.y() as f64);
            }
        });
        self.layer.add_controller(drag);
    }

    /// Back to where it was when there is no room.
    fn drop_at(self: &Rc<Self>, from: &Placed, (col, row): (i32, i32)) {
        let to = Placed { col, row, ..from.clone() };
        let fits = to.fits(self.grid(), self.shown.borrow().iter().map(|s| &s.placed).filter(|p| *p != from));
        match self.kept(from) {
            Some(i) if fits => self.change(|p| p[i] = to),
            _ => self.show(),
        }
    }

    fn press(&self, placed: &Placed, x: f64, y: f64) {
        let action = self.shown.borrow().iter().find(|s| s.placed == *placed).and_then(|s| s.actions.borrow().iter().rev().find(|a| a.contains(x, y)).cloned());
        let Some(app) = desktop(&placed.app) else { return };
        match action {
            Some(action) => activate(&app, &placed.app, &action),
            None => apps::show(app.upcast_ref()),
        }
    }

    // ---- menu -----------------------------------------------------------------

    fn open_menu(self: &Rc<Self>, x: f64, y: f64) {
        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let on = self.at(x, y).map(|i| self.shown.borrow()[i].placed.clone());
        let add = |name: &str, f: Box<dyn Fn(&Rc<Widgets>)>| {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    f(&this);
                }
            });
            actions.add_action(&action);
        };
        if let Some(placed) = on {
            let script = desktop(&placed.app).and_then(|a| iconscript::find(&a)).and_then(|s| s.script());
            let sizes = gio::Menu::new();
            for s in SIZES.iter().filter(|s| script.as_ref().is_some_and(|script| script.draws(s)) && **s != placed.surface) {
                let label = format!("Make {}", label(s).0);
                sizes.append(Some(&label), Some(&format!("widget.{}", s.size)));
                let (placed, s) = (placed.clone(), *s);
                add(s.size, Box::new(move |this| this.resize(&placed, s)));
            }
            menu.append_section(None, &sizes);
            let private = gio::Menu::new();
            for (source, what, allowed) in script.iter().flat_map(|s| sources::private(&placed.app, &s.needs)) {
                private.append(Some(&permission(what, allowed)), Some(&format!("widget.{source}")));
                let app = placed.app.clone();
                add(source, Box::new(move |_| sources::set_allowed(&app, source, !allowed)));
            }
            menu.append_section(None, &private);
            let last = gio::Menu::new();
            last.append(Some("Remove Widget"), Some("widget.remove"));
            menu.append_section(None, &last);
            add("remove", Box::new(move |this| {
                if let Some(i) = this.kept(&placed) {
                    this.change(|p| {
                        p.remove(i);
                    });
                }
            }));
        } else {
            menu.append(Some("Add Widget…"), Some("widget.add"));
            add("add", Box::new(|this| this.choose()));
            menu.append(Some("Desktop Settings…"), Some("widget.settings"));
            add("settings", Box::new(|_| crate::desktopicons::settings()));
        }
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.insert_action_group("widget", Some(&actions));
        popover.add_css_class("dash-menu");
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.close_menu();
        popover.set_parent(&self.layer);
        // after its action ran, hence the idle
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |p| {
            let (p, weak) = (p.clone(), weak.clone());
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade().filter(|this| this.menu.borrow().as_ref() == Some(&p)) {
                    this.close_menu();
                }
            });
        });
        self.menu.replace(Some(popover.clone()));
        popover.popup();
    }

    fn close_menu(&self) {
        let Some(menu) = self.menu.take() else { return };
        menu.popdown();
        if menu.parent().is_some() {
            menu.unparent();
        }
    }

    /// Where it is, or in the first place where the new size fits.
    fn resize(self: &Rc<Self>, from: &Placed, surface: Surface) {
        let Some(i) = self.kept(from) else { return };
        let others: Vec<Placed> = self.shown.borrow().iter().map(|s| s.placed.clone()).filter(|p| p != from).collect();
        let here = Placed { surface, ..from.clone() };
        let to = if here.fits(self.grid(), others.iter()) { Some(here) } else { free(&from.app, surface, self.grid(), &others) };
        match to {
            Some(to) => self.change(|p| p[i] = to),
            None => self.tell("There is no room for this size on the desktop."),
        }
    }

    // ---- adding -----------------------------------------------------------------

    /// A window with all widgets there are.
    pub fn choose(self: &Rc<Self>) {
        if let Some(window) = &*self.chooser.borrow() {
            window.present();
            return;
        }
        let list = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).margin_bottom(24).margin_start(24).margin_end(24).build();
        let mut any = false;
        for app in apps::all() {
            let Ok(app) = app.downcast::<gio::DesktopAppInfo>() else { continue };
            let sizes: Vec<Surface> = match iconscript::find(&app).and_then(|s| s.script()) {
                Some(script) => SIZES.into_iter().filter(|s| script.draws(s)).collect(),
                None => continue,
            };
            if sizes.is_empty() {
                continue;
            }
            any = true;
            list.append(&gtk::Label::builder().label(app.display_name()).xalign(0.0).margin_top(12).css_classes(["title-3"]).build());
            let row = gtk::Box::builder().spacing(8).build();
            for surface in sizes {
                let Some(source) = iconscript::find(&app) else { continue };
                let id = source.id.clone();
                let (preview, _) = liveicon::app_widget(&app, source, surface, PREVIEW, Rc::default());
                let (size, what) = label(&surface);
                let button = gtk::Button::builder().child(&preview).tooltip_text(format!("Add {} ({what})", app.display_name())).css_classes(["flat", "widget-choice"]).build();
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.add(&id, surface);
                    }
                });
                let item = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).valign(gtk::Align::Start).build();
                item.append(&button);
                item.append(&gtk::Label::builder().label(size).css_classes(["dim-label"]).build());
                row.append(&item);
            }
            list.append(&row);
        }
        let content: gtk::Widget = if any {
            gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).build().upcast()
        } else {
            adw::StatusPage::builder().icon_name("view-grid-symbolic").title("No Widgets").description("None of your apps has a widget.").build().upcast()
        };
        let view = adw::ToolbarView::builder().content(&content).build();
        view.add_top_bar(&adw::HeaderBar::new());
        let window = adw::Window::builder().application(&self.app).title("Add Widget").content(&view).default_width(800).default_height(640).build();
        let weak = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() {
                this.chooser.take();
            }
            glib::Propagation::Proceed
        });
        window.present();
        self.chooser.replace(Some(window));
    }

    fn add(self: &Rc<Self>, id: &str, surface: Surface) {
        let others: Vec<Placed> = self.shown.borrow().iter().map(|s| s.placed.clone()).collect();
        let Some(placed) = free(id, surface, self.grid(), &others) else {
            return self.tell("There is no room for this widget on the desktop.");
        };
        self.change(|p| p.push(placed));
        let Some(window) = self.chooser.take() else { return };
        // it is on the desktop and works; may it know the rest?
        let app = desktop(id);
        let script = app.as_ref().and_then(iconscript::find).and_then(|s| s.script());
        let ask: Vec<_> = script.iter().flat_map(|s| sources::private(id, &s.needs)).filter(|(_, _, allowed)| !allowed).map(|(s, what, _)| (s, what)).collect();
        let Some((source, what)) = ask.first().copied() else { return window.close() };
        let name = app.map(|a| a.display_name().to_string()).unwrap_or_default();
        let dialog = adw::AlertDialog::new(Some(&format!("Let {name} {what}?")), Some("You can change this in the menu of the widget."));
        dialog.add_responses(&[("no", "Don’t Allow"), ("yes", "Allow")]);
        dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
        dialog.set_close_response("no");
        let id = id.to_string();
        dialog.connect_response(None, {
            let window = window.clone();
            move |_, response| {
                if response == "yes" {
                    sources::set_allowed(&id, source, true);
                }
                let window = window.clone();
                glib::idle_add_local_once(move || window.destroy());
            }
        });
        dialog.present(Some(&window));
    }

    fn tell(&self, text: &str) {
        let dialog = adw::AlertDialog::new(Some("No Room"), Some(text));
        dialog.add_response("ok", "OK");
        match &*self.chooser.borrow() {
            Some(window) => dialog.present(Some(window)),
            None => dialog.present(None::<&gtk::Widget>),
        }
    }
}

fn label(s: &Surface) -> (&'static str, &'static str) {
    match s.size {
        "small" => ("Small", "small"),
        "medium" => ("Medium", "medium"),
        _ => ("Large", "large"),
    }
}

/// The menu item that changes what an app may know.
pub fn permission(what: &str, allowed: bool) -> String {
    if allowed { format!("Don’t Let It {what}") } else { format!("Let It {what}") }
}

/// Do what a press on a widget means: an action of the app over
/// org.freedesktop.Application, which starts it if need be, or one of its
/// desktop file.
fn activate(app: &gio::DesktopAppInfo, id: &str, action: &Action) {
    let context = gdk::Display::default().map(|d| d.app_launch_context());
    if app.boolean("DBusActivatable") {
        let mut about: HashMap<&str, glib::Variant> = HashMap::new();
        // so it may come to the front
        if let Some(token) = context.and_then(|c| c.startup_notify_id(Some(app), &[])) {
            about.insert("activation-token", token.to_variant());
            about.insert("desktop-startup-id", token.to_variant());
        }
        let target: Vec<glib::Variant> = action.target.iter().map(|t| t.to_variant()).collect();
        let args = (action.name.as_str(), target, about).to_variant();
        let path = format!("/{}", id.replace('.', "/").replace('-', "_"));
        let (id, name) = (id.to_string(), action.name.clone());
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |bus| {
            let Ok(bus) = bus else { return };
            bus.call(Some(&id), &path, "org.freedesktop.Application", "ActivateAction", Some(&args), None, gio::DBusCallFlags::NONE, -1, gio::Cancellable::NONE, {
                let id = id.clone();
                move |r| {
                    if let Err(e) = r {
                        eprintln!("splash-shell: action {name} of {id}: {}", e.message());
                    }
                }
            });
        });
    } else if app.list_actions().iter().any(|a| *a == action.name) {
        app.launch_action(&action.name, context.as_ref());
    } else {
        eprintln!("splash-shell: {id} has no action {}: it needs DBusActivatable=true, or a [Desktop Action {}]", action.name, action.name);
        apps::show(app.upcast_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(size: &str, col: i32, row: i32) -> Placed {
        Placed { app: "org.x.App".into(), surface: super::size(size).unwrap(), col, row }
    }

    #[test]
    fn sizes_and_grid() {
        assert_eq!(SIZES.map(|s| (s.width, s.height)), [(160, 160), (336, 160), (336, 336)]);
        assert_eq!(SIZES.map(|s| placed(s.size, 0, 0)).map(|p| (p.cols(), p.rows())), [(1, 1), (2, 1), (2, 2)]);
        // all of it is on the screen, and not below the bar
        for (w, h) in [(1280, 800), (1920, 1080), (3840, 2160)] {
            let (cols, rows) = grid(w, h);
            let (x, y) = placed("small", cols - 1, rows - 1).position();
            assert!(cols > 5 && rows > 2 && x as i32 + CELL + MARGIN <= w && y as i32 + CELL + MARGIN <= h);
        }
        assert!(placed("small", 0, 0).position().1 as i32 >= BAR);
        for at in [(0, 0), (3, 2)] {
            let (x, y) = placed("small", at.0, at.1).position();
            assert_eq!(cell(x + 60.0, y - 60.0), at);
        }
    }

    #[test]
    fn finds_room() {
        let grid = (3, 2);
        let mut all = Vec::new();
        for (size, at) in [("medium", (0, 0)), ("small", (0, 1)), ("small", (1, 1)), ("small", (2, 0)), ("small", (2, 1))] {
            let p = free("org.x.App", super::size(size).unwrap(), grid, &all).unwrap();
            assert_eq!((p.col, p.row), at);
            all.push(p);
        }
        assert_eq!(free("org.x.App", SIZES[0], grid, &all), None);
        assert_eq!(free("org.x.App", SIZES[2], (1, 5), &[]), None);
        assert!(!placed("small", 1, 0).fits(grid, all.iter()));
        assert!(!placed("medium", 2, 0).fits(grid, [].iter()));
        assert!(!placed("small", -1, 0).fits(grid, [].iter()));
    }

    #[test]
    fn is_kept() {
        let all = vec![placed("small", 0, 0), placed("large", 4, 1)];
        assert_eq!(parse(&write(&all)), all);
        assert_eq!(parse("a small 1\nb huge 1 1\nc small -1 0\nd small 1 9999999\n\n"), []);
    }
}
