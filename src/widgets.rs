//! Widgets on the desktop: what an app draws with its script's `widget`
//! function (iconscript.rs), on the grid of the desktop (desk.rs), over the
//! wallpaper of the primary monitor.
//!
//! The right button on the desktop adds one; on a widget it changes the
//! size, what it may know, or removes it. Drag to move: an outline shows
//! where it goes, and the squares of the grid. A press does the action the script put there, or else
//! opens the app. Which ones there are is kept in
//! ~/.config/splash-shell/widgets, one per line: `<desktop id> <size>
//! <column> <row>`, where -1 is the last column or row (desk.rs).

use crate::desktopicons::DesktopIcons;
use crate::desk::{Area, Block, Corner, Grid, Slot, Span};
use crate::iconscript::{self, Action, Surface};
use crate::layout::BAR_HEIGHT;
use crate::liveicon::{self, Actions};
use crate::{apps, desk, newfile, sources};
use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// What the scripts draw for: a small one, and the space between two. On
/// the desktop they are as large as their squares.
const CELL: i32 = 160;
const GAP: i32 = 16;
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
    slot: Slot,
}

impl Placed {
    fn area(&self, grid: &Grid) -> Area {
        grid.place(self.slot, span(&self.surface))
    }

    fn block(&self, grid: &Grid) -> Block {
        grid.block(self.slot, span(&self.surface))
    }
}

/// A small one has two by two squares.
fn span(s: &Surface) -> Span {
    (2 * (s.width + GAP) / (CELL + GAP), 2 * (s.height + GAP) / (CELL + GAP))
}

/// How much larger than drawn for they are.
fn scale(grid: &Grid) -> f64 {
    grid.size((2, 2)).0 as f64 / CELL as f64
}

/// The first line of the file: its places are on the grid that the icons are
/// on too. (An older shell skips it, it has no meaning there.)
const MARK: &str = "# desktop-grid";

fn parse(text: &str) -> Vec<Placed> {
    let line = |l: &str| {
        let mut w = l.split_whitespace();
        Some(Placed { app: w.next()?.into(), surface: size(w.next()?)?, slot: desk::parse(w.next()?, w.next()?)? })
    };
    let mut all: Vec<Placed> = text.lines().filter_map(line).collect();
    if !text.starts_with(MARK) {
        // from when a small widget was one square of a grid of their own
        let twice = |n: i32| if n < 0 { 2 * n + 1 } else { 2 * n };
        for p in &mut all {
            p.slot = Slot { col: twice(p.slot.col), row: twice(p.slot.row) };
        }
    }
    all
}

fn write(placed: &[Placed]) -> String {
    let all: String = placed.iter().map(|p| format!("{} {} {} {}\n", p.app, p.surface.size, p.slot.col, p.slot.row)).collect();
    format!("{MARK}\n{all}")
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

/// One that is held, and once it moves an outline of where it would go.
struct Held {
    placed: Placed,
    widget: gtk::Overlay,
    target: Option<(gtk::Box, gtk::DrawingArea, Slot)>,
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
    on_shown: RefCell<Option<Box<dyn Fn(Vec<Block>)>>>,
    /// for the menu of the desktop
    icons: RefCell<std::rc::Weak<DesktopIcons>>,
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
            on_shown: RefCell::default(),
            icons: RefCell::default(),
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

    /// Call `f` with where they are, whenever that changes.
    pub fn connect_shown(&self, f: impl Fn(Vec<Block>) + 'static) {
        self.on_shown.replace(Some(Box::new(f)));
    }

    /// The files on the desktop are made in the menu here.
    pub fn set_icons(&self, icons: &Rc<DesktopIcons>) {
        self.icons.replace(Rc::downgrade(icons));
    }

    fn grid(&self) -> Grid {
        Grid::new(self.screen.get(), BAR_HEIGHT)
    }

    /// Where all but `not` are.
    fn taken(&self, not: Option<&Placed>) -> Vec<Block> {
        let grid = self.grid();
        self.shown.borrow().iter().map(|s| &s.placed).filter(|p| Some(*p) != not).map(|p| p.block(&grid)).collect()
    }

    /// Build all of them again.
    fn show(self: &Rc<Self>) {
        self.close_menu();
        for s in self.shown.take() {
            self.layer.remove(&s.widget);
        }
        let grid = self.grid();
        let mut shown: Vec<Shown> = Vec::new();
        let mut taken: Vec<Block> = Vec::new();
        for placed in self.placed.borrow().iter() {
            // from a larger screen: where there is room, for now
            let mut placed = placed.clone();
            if !grid.fits(&placed.block(&grid), &taken) {
                let at = placed.area(&grid);
                let Some(slot) = grid.nearest(span(&placed.surface), (at.x as f64, at.y as f64), &taken) else { continue };
                placed.slot = slot;
            }
            let area = placed.area(&grid);
            let Some(app) = desktop(&placed.app) else { continue };
            let Some(source) = iconscript::find(&app) else { continue };
            let (widget, actions) = liveicon::app_widget(&app, source, placed.surface, scale(&grid), self.covered.clone());
            self.layer.put(&widget, area.x as f64, area.y as f64);
            taken.push(placed.block(&grid));
            shown.push(Shown { placed, widget, actions });
        }
        self.shown.replace(shown);
        if let Some(f) = &*self.on_shown.borrow() {
            f(taken);
        }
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

        let held: Rc<RefCell<Option<Held>>> = Rc::default();
        let drag = gtk::GestureDrag::new();
        let (weak, h) = (Rc::downgrade(self), held.clone());
        drag.connect_drag_begin(move |_, x, y| {
            let Some(this) = weak.upgrade() else { return };
            h.replace(this.at(x, y).map(|i| {
                let s = &this.shown.borrow()[i];
                Held { placed: s.placed.clone(), widget: s.widget.clone(), target: None }
            }));
        });
        let (weak, h) = (Rc::downgrade(self), held.clone());
        drag.connect_drag_update(move |_, dx, dy| {
            let (Some(this), Some(held)) = (weak.upgrade(), &mut *h.borrow_mut()) else { return };
            // not when they were built again in the meantime
            if held.widget.parent().is_some() && (held.target.is_some() || dx.hypot(dy) > DRAG) {
                this.drag_to(held, dx, dy);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |g, _, _| {
            let Some(this) = weak.upgrade() else { return };
            let Some(Held { placed, widget, target }) = held.take() else { return };
            if let Some((outline, squares, _)) = &target {
                this.layer.remove(outline);
                this.layer.remove(squares);
            }
            if widget.parent().is_none() {
                return;
            }
            if let Some((_, _, slot)) = target {
                match this.kept(&placed) {
                    Some(i) => this.change(|p| p[i] = Placed { slot, ..placed }),
                    None => this.show(),
                }
            } else if let Some((x, y)) = g.start_point() {
                let Some(p) = this.layer.compute_point(&widget, &graphene::Point::new(x as f32, y as f32)) else { return };
                this.press(&placed, p.x() as f64, p.y() as f64);
            }
        });
        self.layer.add_controller(drag);
    }

    /// The widget goes along with the pointer, the outline to the nearest
    /// place with room for it.
    fn drag_to(&self, held: &mut Held, dx: f64, dy: f64) {
        let (grid, from) = (self.grid(), held.placed.area(&self.grid()));
        let (outline, _, slot) = held.target.get_or_insert_with(|| {
            let outline = desk::outline(false);
            outline.set_size_request(from.w, from.h);
            self.layer.put(&outline, from.x as f64, from.y as f64);
            // below all of them, and the one that is held above
            outline.insert_after(&self.layer, None::<&gtk::Widget>);
            let squares = desk::squares(grid, self.screen.get());
            self.layer.put(&squares, 0.0, 0.0);
            squares.insert_after(&self.layer, None::<&gtk::Widget>);
            held.widget.insert_before(&self.layer, None::<&gtk::Widget>);
            held.widget.add_css_class("held");
            (outline, squares, held.placed.slot)
        });
        let (x, y) = (from.x as f64 + dx, from.y as f64 + dy);
        self.layer.move_(&held.widget, x, y);
        *slot = grid.nearest(span(&held.placed.surface), (x, y), &self.taken(Some(&held.placed))).unwrap_or(held.placed.slot);
        let to = grid.place(*slot, span(&held.placed.surface));
        self.layer.move_(outline, to.x as f64, to.y as f64);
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
            // all of them, with a mark at the one it has
            for s in SIZES.iter().filter(|s| **s == placed.surface || script.as_ref().is_some_and(|script| script.draws(s))) {
                sizes.append(Some(label(s).0), Some(&format!("widget.size::{}", s.size)));
            }
            let action = gio::SimpleAction::new_stateful("size", Some(glib::VariantTy::STRING), &placed.surface.size.to_variant());
            let (weak, p) = (Rc::downgrade(self), placed.clone());
            action.connect_activate(move |_, to| {
                let to = to.and_then(|v| v.str()).and_then(size).filter(|s| *s != p.surface);
                if let (Some(this), Some(to)) = (weak.upgrade(), to) {
                    this.resize(&p, to);
                }
            });
            actions.add_action(&action);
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
            // only where they would be seen
            if let Some(icons) = self.icons.borrow().upgrade().filter(|i| i.shows_files()) {
                let new = gio::Menu::new();
                new.append(Some("New Folder…"), Some("widget.new::folder"));
                new.append_submenu(Some("New File"), &newfile::menu("widget.new", newfile::templates().as_deref()));
                menu.append_section(None, &new);
                let action = gio::SimpleAction::new("new", Some(glib::VariantTy::STRING));
                action.connect_activate(move |_, what| {
                    if let Some(what) = what.and_then(|w| w.str()) {
                        icons.create(what, (x, y));
                    }
                });
                actions.add_action(&action);
            }
            let ours = gio::Menu::new();
            ours.append(Some("Add Widget…"), Some("widget.add"));
            add("add", Box::new(|this| this.choose()));
            ours.append(Some("Desktop Settings…"), Some("widget.settings"));
            menu.append_section(None, &ours);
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
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |p| {
            if let Some(this) = weak.upgrade().filter(|this| this.menu.borrow().as_ref() == Some(p)) {
                this.close_menu();
            }
        });
        self.menu.replace(Some(popover.clone()));
        popover.popup();
    }

    fn close_menu(&self) {
        // no longer borrowed when it says that it closed
        let menu = self.menu.take();
        menu.into_iter().for_each(desk::retire);
    }

    /// Where it is, or in the nearest place where the new size fits.
    fn resize(self: &Rc<Self>, from: &Placed, surface: Surface) {
        let Some(i) = self.kept(from) else { return };
        let (grid, taken) = (self.grid(), self.taken(Some(from)));
        let new = Placed { surface, ..from.clone() };
        let area = new.area(&grid);
        let slot = if grid.fits(&new.block(&grid), &taken) { Some(from.slot) } else { grid.nearest(span(&surface), (area.x as f64, area.y as f64), &taken) };
        match slot {
            Some(slot) => self.change(|p| p[i] = Placed { app: from.app.clone(), surface, slot }),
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
        let Some(slot) = self.grid().free(span(&surface), Corner::TopLeft, &self.taken(None)) else {
            return self.tell("There is no room for this widget on the desktop.");
        };
        self.change(|p| p.push(Placed { app: id.into(), surface, slot }));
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
        Placed { app: "org.x.App".into(), surface: super::size(size).unwrap(), slot: Slot { col, row } }
    }

    #[test]
    fn sizes() {
        assert_eq!(SIZES.map(|s| (s.width, s.height)), [(160, 160), (336, 160), (336, 336)]);
        assert_eq!(SIZES.map(|s| span(&s)), [(2, 2), (4, 2), (4, 4)]);
        let grid = Grid::new((1280, 800), BAR_HEIGHT);
        // a large one is as wide as two small ones beside each other
        let (a, b, large) = (placed("small", 0, 0).area(&grid), placed("small", 2, 2).area(&grid), placed("large", 0, 0).area(&grid));
        assert_eq!((large.x, large.y, large.x + large.w, large.y + large.h), (a.x, a.y, b.x + b.w, b.y + b.h));
        assert!(a.y >= BAR_HEIGHT);
        // what is drawn fills its squares
        for screen in [(1280, 800), (1366, 768), (1920, 1080), (2560, 1440)] {
            let grid = Grid::new(screen, BAR_HEIGHT);
            for s in SIZES {
                let (w, h) = grid.size(span(&s));
                let drawn = |n: i32| (n as f64 * scale(&grid)).round() as i32;
                assert!((w - drawn(s.width)).abs() <= 1 && (h - drawn(s.height)).abs() <= 1, "{screen:?} {s:?} {w} {h}");
            }
        }
    }

    #[test]
    fn from_the_old_grid() {
        let old = "org.x.App large 0 0\norg.x.App small 2 1\norg.x.App small -1 -2\n";
        assert_eq!(parse(old), [placed("large", 0, 0), placed("small", 4, 2), placed("small", -1, -3)]);
        // only once
        assert_eq!(parse(&write(&parse(old))), parse(old));
    }

    #[test]
    fn is_kept() {
        let all = vec![placed("small", 0, 0), placed("large", 4, 1), placed("medium", -1, -2)];
        assert_eq!(parse(&write(&all)), all);
        assert_eq!(parse("a small 1\nb huge 1 1\nc small x 0\nd small 1 9999999\n\n"), []);
    }
}
