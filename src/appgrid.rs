//! The overview's app grid: pages of apps and folders (GNOME's), side by
//! side with dots below.
//!
//! Drop an app on another to put both in a folder, on a folder to add it;
//! hold it at the side of the screen to turn the page. An open folder lies
//! over the pages, nine apps at a time: drop an app beside it to take it out, press beside it to
//! close it, press its name to change that. The menu of an app does all of
//! this as well (a touchscreen swipes the pages, so it does not drag).
//!
//! What is in which folder: folders.rs. The tiles of apps come from the
//! overview, which has their menu too.

use crate::arriving;
use crate::folders::{self, Folders, Item};
use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// This close to the side, a held app turns the page, this often.
const EDGE: f64 = 70.0;
const TURN: Duration = Duration::from_millis(700);
/// The tile of an app icon is this large, in the 96 pixels of the icon.
const FOLDER: i32 = 84;

/// A folder is a square of three by three, closed and open, however many
/// apps are in it; an open one has pages when there are more.
const SIDE: usize = 3;
/// That square when it is open.
const SHEET: i32 = 480;
/// What the name and the dots need above and below it.
const AROUND_SHEET: i32 = 90;
/// An app in it, with its name.
const ROW: i32 = 143;

/// Rows on a page of an open folder: fewer where the screen is too low.
fn sheet_rows(height: i32) -> usize {
    let room = height - AROUND_SHEET - (SHEET - SIDE as i32 * ROW);
    (room / ROW).clamp(1, SIDE as i32) as usize
}

/// What the overview does for the grid.
pub struct Hooks {
    pub tile: Box<dyn Fn(&gio::AppInfo) -> gtk::Button>,
    /// show this menu at a tile
    pub menu: Box<dyn Fn(&gtk::Widget, &gio::Menu, &gio::SimpleActionGroup)>,
    /// the tiles are about to go: an open menu has to go first
    pub closing: Box<dyn Fn()>,
    /// the keyboard goes back to the search
    pub search: Box<dyn Fn()>,
}

/// What is dragged: the id of an app.
#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "SplashGridApp")]
struct Held(String);

pub struct AppGrid {
    pub widget: gtk::Overlay,
    pages: adw::Carousel,
    /// the pages with their dots; gone behind an open folder
    column: gtk::Box,
    /// over the pages while a folder is open
    around: gtk::Overlay,
    card: gtk::Box,
    name: gtk::EditableLabel,
    /// the glass, with the pages of the open folder in it
    sheet: gtk::Box,
    inside: adw::Carousel,
    file: PathBuf,
    folders: RefCell<Folders>,
    apps: RefCell<Vec<gio::AppInfo>>,
    /// rows, columns
    mode: Cell<(u32, u32)>,
    margin: Cell<i32>,
    open: RefCell<Option<String>>,
    dragging: Cell<bool>,
    /// fill it when the app that is held is let go: its tile has to stay
    stale: Cell<bool>,
    /// the side it is held at: -1, 0, 1
    side: Cell<i32>,
    hooks: OnceCell<Hooks>,
}

fn id(app: &gio::AppInfo) -> String {
    app.id().map(|i| i.to_string()).unwrap_or_default()
}

fn clear(grid: &gtk::Grid) {
    while let Some(c) = grid.first_child() {
        grid.remove(&c);
    }
}

/// Take pages away until there are this many. The others stay, so that it
/// stays at the one that is looked at.
fn trim(pages: &adw::Carousel, n: usize) {
    while pages.n_pages() as usize > n {
        pages.remove(&pages.nth_page(pages.n_pages() - 1));
    }
}

/// This page, empty; a new one after the last.
fn empty_page(pages: &adw::Carousel, page: usize, class: &str) -> gtk::Grid {
    let there = (page < pages.n_pages() as usize).then(|| pages.nth_page(page as u32)).and_downcast::<gtk::Grid>();
    let grid = there.unwrap_or_else(|| {
        let grid = gtk::Grid::builder().row_homogeneous(true).column_homogeneous(true).hexpand(true).vexpand(true).css_classes([class]).build();
        pages.append(&grid);
        grid
    });
    clear(&grid);
    grid
}

/// Keeps the tiles of a page that is not full where the others have them.
fn empty_cell() -> gtk::Widget {
    gtk::Box::new(gtk::Orientation::Vertical, 0).upcast()
}

fn action(actions: &gio::SimpleActionGroup, name: &str, f: impl Fn() + 'static) {
    let a = gio::SimpleAction::new(name, None);
    a.connect_activate(move |_, _| f());
    actions.add_action(&a);
}

impl AppGrid {
    /// `file`: where the folders are kept.
    pub fn new(file: PathBuf) -> Rc<AppGrid> {
        // no paging with the mouse button: that drags apps
        let pages = adw::Carousel::builder().allow_scroll_wheel(true).allow_mouse_drag(false).vexpand(true).hexpand(true).build();
        let dots = adw::CarouselIndicatorDots::builder().carousel(&pages).halign(gtk::Align::Center).build();
        let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).css_classes(["grid-pages"]).build();
        column.append(&pages);
        column.append(&dots);

        let name = gtk::EditableLabel::builder().xalign(0.5).halign(gtk::Align::Center).tooltip_text("Rename").css_classes(["folder-name"]).build();
        let inside = adw::Carousel::builder().allow_scroll_wheel(true).allow_mouse_drag(false).vexpand(true).hexpand(true).build();
        let sheet = gtk::Box::builder().halign(gtk::Align::Center).overflow(gtk::Overflow::Hidden).css_classes(["folder-sheet"]).build();
        sheet.append(&inside);
        let inside_dots = adw::CarouselIndicatorDots::builder().carousel(&inside).halign(gtk::Align::Center).build();
        let card = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
        card.add_css_class("folder-card");
        card.append(&name);
        card.append(&sheet);
        card.append(&inside_dots);
        let around = gtk::Overlay::builder().child(&gtk::Box::new(gtk::Orientation::Vertical, 0)).css_classes(["around-folder"]).visible(false).build();
        around.add_overlay(&card);
        let widget = gtk::Overlay::builder().child(&column).build();
        widget.add_overlay(&around);

        let this = Rc::new(AppGrid {
            widget,
            pages,
            column,
            around,
            card,
            name,
            sheet,
            inside,
            folders: RefCell::new(Folders::load(&file)),
            file,
            apps: RefCell::default(),
            mode: Cell::new((3, 8)),
            margin: Cell::new(0),
            open: RefCell::default(),
            dragging: Cell::new(false),
            stale: Cell::new(false),
            side: Cell::new(0),
            hooks: OnceCell::new(),
        });
        this.connect();
        this
    }

    /// Has to be there before the grid is filled.
    pub fn set_hooks(&self, hooks: Hooks) {
        let _ = self.hooks.set(hooks);
    }

    fn hooks(&self) -> &Hooks {
        self.hooks.get().expect("hooks come first")
    }

    fn connect(self: &Rc<Self>) {
        let beside = |this: &Rc<Self>, x: f64, y: f64| {
            let at = graphene::Point::new(x as f32, y as f32);
            !this.card.compute_bounds(&this.around).is_some_and(|b| b.contains_point(&at))
        };
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, _, x, y| {
            let Some(this) = weak.upgrade().filter(|this| beside(this, x, y)) else { return };
            this.close();
        });
        self.around.add_controller(click);

        let out = gtk::DropTarget::new(Held::static_type(), gdk::DragAction::MOVE);
        let weak = Rc::downgrade(self);
        out.connect_drop(move |_, held, x, y| match (weak.upgrade(), held.get::<Held>()) {
            (Some(this), Ok(Held(app))) if beside(&this, x, y) => {
                this.change(|f| f.remove(&app));
                true
            }
            _ => false,
        });
        self.around.add_controller(out);

        let weak = Rc::downgrade(self);
        self.name.connect_editing_notify(move |name| {
            let Some(this) = weak.upgrade().filter(|_| !name.is_editing()) else { return };
            let open = this.open.borrow().clone();
            if let Some(from) = open.filter(|f| *f != name.text().as_str()) {
                let to = this.folders.borrow_mut().rename(&from, &name.text());
                this.open.replace(Some(to));
                this.change(|_| ());
            }
            (this.hooks().search)();
        });

        let motion = gtk::DropControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, _| {
            let Some(this) = weak.upgrade() else { return };
            this.held_at(x);
        });
        self.widget.add_controller(motion);
    }

    /// At a side: turn the page for as long as it is held there.
    fn held_at(self: &Rc<Self>, x: f64) {
        let side = if x < EDGE {
            -1
        } else if x > self.widget.width() as f64 - EDGE {
            1
        } else {
            0
        };
        if self.side.replace(side) != 0 || side == 0 {
            return;
        }
        let this = self.clone();
        glib::timeout_add_local(TURN, move || {
            let side = if this.dragging.get() { this.side.get() } else { 0 };
            this.side.set(side);
            if side == 0 {
                return glib::ControlFlow::Break;
            }
            this.turn(side);
            glib::ControlFlow::Continue
        });
    }

    /// The next or previous page, of the folder when one is open.
    fn turn(&self, by: i32) {
        let pages = if self.open.borrow().is_some() { &self.inside } else { &self.pages };
        let to = pages.position().round() as i32 + by;
        if (0..pages.n_pages() as i32).contains(&to) {
            pages.scroll_to(&pages.nth_page(to as u32), true);
        }
    }

    // ---- filling ----------------------------------------------------------------

    /// `mode`: rows x columns; `side`: free space left and right of them.
    pub fn fill(self: &Rc<Self>, apps: Vec<gio::AppInfo>, mode: (u32, u32), side: i32) {
        self.margin.set(side);
        self.apps.replace(apps);
        self.mode.set(mode);
        self.refill();
    }

    fn refill(self: &Rc<Self>) {
        self.stale.set(self.dragging.get());
        if self.stale.get() {
            return;
        }
        (self.hooks().closing)();
        let items = self.folders.borrow().items(&self.apps.borrow(), id);
        let (rows, cols) = self.mode.get();
        let per_page = ((rows * cols) as usize).max(1);
        trim(&self.pages, items.len().div_ceil(per_page));
        for (page, chunk) in items.chunks(per_page).enumerate() {
            let grid = empty_page(&self.pages, page, "app-grid");
            // on the page, not on the carousel: pages still slide in from
            // the edge of the screen
            grid.set_margin_start(self.margin.get());
            grid.set_margin_end(self.margin.get());
            for i in 0..per_page {
                let (col, row) = ((i as u32 % cols) as i32, (i as u32 / cols) as i32);
                let cell: gtk::Widget = match chunk.get(i) {
                    Some(Item::App(app)) => self.app_tile(app).upcast(),
                    Some(Item::Folder(name, apps)) => self.folder_tile(name, apps).upcast(),
                    None => empty_cell(),
                };
                grid.attach(&cell, col, row, 1, 1);
            }
        }
        self.fill_card();
    }

    /// What is in the open folder; one that is gone closes.
    fn fill_card(self: &Rc<Self>) {
        let Some(open) = self.open.borrow().clone() else { return trim(&self.inside, 0) };
        let items = self.folders.borrow().items(&self.apps.borrow(), id);
        let apps = items.into_iter().find_map(|i| match i {
            Item::Folder(name, apps) if name == open => Some(apps),
            _ => None,
        });
        let Some(apps) = apps else { return self.close() };
        self.name.set_text(&open);
        let rows = sheet_rows(self.widget.height());
        self.sheet.set_size_request(SHEET, SHEET - (SIDE - rows) as i32 * ROW);
        trim(&self.inside, apps.len().div_ceil(SIDE * rows));
        for (page, chunk) in apps.chunks(SIDE * rows).enumerate() {
            let grid = empty_page(&self.inside, page, "folder-page");
            for i in 0..SIDE * rows {
                let cell = chunk.get(i).map_or_else(empty_cell, |app| self.app_tile(app).upcast());
                grid.attach(&cell, (i % SIDE) as i32, (i / SIDE) as i32, 1, 1);
            }
        }
    }

    fn app_tile(self: &Rc<Self>, app: &gio::AppInfo) -> gtk::Button {
        let tile = (self.hooks().tile)(app);
        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).propagation_phase(gtk::PropagationPhase::Capture).build();
        let held = Held(id(app));
        drag.connect_prepare(move |d, _, _| {
            let touch = d.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
            (!touch).then(|| gdk::ContentProvider::for_value(&held.to_value()))
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |d, _| {
            let (Some(this), Some(tile)) = (weak.upgrade(), d.widget()) else { return };
            this.dragging.set(true);
            // the icon alone, without the name
            let icon = tile.first_child().and_then(|c| c.first_child()).unwrap_or(tile.clone());
            d.set_icon(Some(&gtk::WidgetPaintable::new(Some(&icon))), icon.width() / 2, icon.height() / 2);
            tile.add_css_class("held");
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |d, _, _| {
            d.widget().inspect(|tile| tile.remove_css_class("held"));
            // the drag is not done with the tile yet
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                let Some(this) = weak.upgrade() else { return };
                this.dragging.set(false);
                if this.stale.get() {
                    this.refill();
                }
            });
        });
        tile.add_controller(drag);
        // in an open folder there is nothing to put together
        if self.folders.borrow().of(&id(app)).is_none() {
            let other = id(app);
            self.takes(&tile, move |this, app| {
                // not on itself
                if app == other {
                    return;
                }
                this.group(&[other.clone(), app]);
            });
        }
        tile
    }

    fn takes(self: &Rc<Self>, tile: &gtk::Button, f: impl Fn(&Rc<Self>, String) + 'static) {
        let drop = gtk::DropTarget::new(Held::static_type(), gdk::DragAction::MOVE);
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, held, _, _| {
            let (Some(this), Ok(Held(app))) = (weak.upgrade(), held.get::<Held>()) else { return false };
            f(&this, app);
            true
        });
        tile.add_controller(drop);
    }

    fn folder_tile(self: &Rc<Self>, name: &str, apps: &[gio::AppInfo]) -> gtk::Button {
        // the open folder in small: filled from the top left
        let icons = gtk::Grid::builder()
            .row_homogeneous(true)
            .column_homogeneous(true)
            .row_spacing(1)
            .column_spacing(1)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .vexpand(true)
            .build();
        for i in 0..SIDE * SIDE {
            let image = gtk::Image::builder().pixel_size(22).build();
            icons.attach(&image, (i % SIDE) as i32, (i / SIDE) as i32, 1, 1);
            let Some(app) = apps.get(i) else { continue };
            if let Some(icon) = app.icon() {
                image.set_from_gicon(&icon);
            }
            if arriving::stands_for(app).is_some_and(|(_, s)| s != arriving::State::Offloaded) {
                image.add_css_class("arriving");
            }
        }
        // the margin that app icons have around their tile
        let margin = (96 - FOLDER) / 2;
        let glass = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .width_request(FOLDER)
            .height_request(FOLDER)
            .margin_top(margin)
            .margin_bottom(margin)
            .margin_start(margin)
            .margin_end(margin)
            .css_classes(["folder-icon"])
            .build();
        glass.append(&icons);
        let label = gtk::Label::builder().label(name).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(14).build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&glass);
        content.append(&label);
        // typing goes on in the search
        let tile = gtk::Button::builder().child(&content).halign(gtk::Align::Center).valign(gtk::Align::Center).focus_on_click(false).css_classes(["app-tile", "folder"]).build();
        let (weak, n) = (Rc::downgrade(self), name.to_string());
        tile.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else { return };
            this.show(&n, false);
        });
        let n = name.to_string();
        self.takes(&tile, move |this, app| this.change(|f| f.add(&n, &app)));

        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (weak, n) = (Rc::downgrade(self), name.to_string());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let (Some(this), Some(tile)) = (weak.upgrade(), g.widget()) else { return };
            this.folder_menu(&tile, &n);
        });
        tile.add_controller(right);
        tile
    }

    // ---- menus ------------------------------------------------------------------

    fn folder_menu(self: &Rc<Self>, tile: &gtk::Widget, name: &str) {
        let (actions, menu) = (gio::SimpleActionGroup::new(), gio::Menu::new());
        menu.append(Some("Open"), Some("app.open"));
        menu.append(Some("Rename…"), Some("app.rename"));
        menu.append(Some("Remove Folder, Keep Apps"), Some("app.dissolve"));
        for (what, edit) in [("open", false), ("rename", true)] {
            let (this, n) = (self.clone(), name.to_string());
            action(&actions, what, move || this.show(&n, edit));
        }
        let (this, n) = (self.clone(), name.to_string());
        action(&actions, "dissolve", move || this.change(|f| f.dissolve(&n)));
        (self.hooks().menu)(tile, &menu, &actions);
    }

    /// What the menu of an app says about folders.
    pub fn extend_menu(self: &Rc<Self>, app: &gio::AppInfo, menu: &gio::Menu, actions: &gio::SimpleActionGroup) {
        let app = id(app);
        let within = self.folders.borrow().of(&app).map(String::from);
        let to = gio::Menu::new();
        for name in self.folders.borrow().names().filter(|n| Some(*n) != within.as_deref()) {
            // an underscore would underline the next letter
            let item = gio::MenuItem::new(Some(&name.replace('_', "__")), None);
            item.set_action_and_target_value(Some("app.folder"), Some(&name.to_variant()));
            to.append_item(&item);
        }
        let new = gio::Menu::new();
        new.append(Some("New Folder"), Some("app.new-folder"));
        to.append_section(None, &new);
        let section = gio::Menu::new();
        section.append_submenu(Some(if within.is_some() { "Move to Folder" } else { "Add to Folder" }), &to);
        if within.is_some() {
            section.append(Some("Remove from Folder"), Some("app.leave-folder"));
        }
        menu.append_section(None, &section);

        let folder = gio::SimpleAction::new("folder", Some(glib::VariantTy::STRING));
        let (this, a) = (self.clone(), app.clone());
        folder.connect_activate(move |_, name| {
            let name = name.and_then(|n| n.str()).unwrap_or_default();
            this.change(|f| f.add(name, &a));
        });
        actions.add_action(&folder);
        let (this, a) = (self.clone(), app.clone());
        action(actions, "leave-folder", move || this.change(|f| f.remove(&a)));
        let this = self.clone();
        action(actions, "new-folder", move || {
            let name = this.group(std::slice::from_ref(&app));
            this.show(&name, true);
        });
    }

    // ---- folders ----------------------------------------------------------------

    fn change(self: &Rc<Self>, f: impl FnOnce(&mut Folders)) {
        f(&mut self.folders.borrow_mut());
        if let Err(e) = self.folders.borrow().save(&self.file) {
            eprintln!("splash-shell: cannot save the folders to {}: {e}", self.file.display());
        }
        self.refill();
    }

    /// Put apps in a new folder; the name it got.
    fn group(self: &Rc<Self>, apps: &[String]) -> String {
        let categories: Vec<String> = apps
            .iter()
            .map(|a| gio::DesktopAppInfo::new(a).and_then(|a| a.categories()).unwrap_or_default().to_string())
            .collect();
        let mut name = String::new();
        self.change(|f| name = f.create(folders::suggest(&categories), apps));
        name
    }

    /// Open a folder, `edit`: to give it another name.
    fn show(self: &Rc<Self>, name: &str, edit: bool) {
        self.open.replace(Some(name.into()));
        // at its first page
        trim(&self.inside, 0);
        self.fill_card();
        self.around.set_visible(self.open.borrow().is_some());
        if self.around.is_visible() {
            self.column.add_css_class("behind");
        }
        if edit {
            self.name.start_editing();
        }
    }

    /// Close the open folder.
    pub fn close(&self) {
        // a name that is being typed counts
        self.name.stop_editing(true);
        if self.open.take().is_some() {
            self.around.set_visible(false);
            self.column.remove_css_class("behind");
            (self.hooks().search)();
        }
    }

    /// The Escape key: true when there was something of ours to leave.
    pub fn escape(&self) -> bool {
        if self.name.is_editing() {
            self.name.stop_editing(false);
            return true;
        }
        let open = self.open.borrow().is_some();
        self.close();
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::*;

    /// The grid with a pointer, like a user:
    ///
    ///     tests/gui.sh
    #[test]
    fn a_square_where_it_fits() {
        assert_eq!([0, 300, 420, 569, 570, 1200].map(sheet_rows), [1, 1, 1, 2, 3, 3]);
    }

    #[test]
    #[ignore = "needs a display"]
    fn folders_by_hand() {
        let home = std::env::temp_dir().join(format!("splash-appgrid-{}", std::process::id()));
        std::fs::create_dir_all(home.join("applications")).unwrap();
        std::env::set_var("XDG_DATA_HOME", &home);
        std::env::set_var("XDG_DATA_DIRS", home.join("none"));
        let names: Vec<String> = ["Chess", "Go", "Mail", "Tetris"].iter().map(|n| n.to_string()).chain((10..24).map(|i| format!("App{i}"))).collect();
        let desktop = |name: &str| format!("org.x.{name}.desktop");
        for name in &names {
            let more = if ["Chess", "Go", "Tetris"].contains(&name.as_str()) { "Categories=Game;" } else { "" };
            let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=true\nIcon=application-x-executable\n{more}\n");
            std::fs::write(home.join("applications").join(desktop(name)), text).unwrap();
        }
        let apps: Vec<gio::AppInfo> = names.iter().map(|n| gio::DesktopAppInfo::new(&desktop(n)).unwrap().upcast()).collect();
        gtk::init().unwrap();

        let file = home.join("folders.json");
        let grid = AppGrid::new(file.clone());
        let menu: Rc<RefCell<Option<(gio::Menu, gio::SimpleActionGroup)>>> = Rc::default();
        let searched = Rc::new(Cell::new(0));
        let (weak, m, s) = (Rc::downgrade(&grid), menu.clone(), searched.clone());
        grid.set_hooks(Hooks {
            tile: Box::new(move |app| {
                let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
                content.append(&gtk::Image::builder().icon_name("application-x-executable").pixel_size(96).build());
                content.append(&gtk::Label::new(Some(&app.display_name())));
                let tile = gtk::Button::builder().child(&content).halign(gtk::Align::Center).valign(gtk::Align::Center).css_classes(["app-tile"]).build();
                let right = gtk::GestureClick::builder().button(3).build();
                let (weak, m, app) = (weak.clone(), m.clone(), app.clone());
                right.connect_pressed(move |_, _, _, _| {
                    let (menu, actions) = (gio::Menu::new(), gio::SimpleActionGroup::new());
                    weak.upgrade().unwrap().extend_menu(&app, &menu, &actions);
                    m.replace(Some((menu, actions)));
                });
                tile.add_controller(right);
                tile
            }),
            menu: {
                let m = menu.clone();
                Box::new(move |_, menu, actions| {
                    m.replace(Some((menu.clone(), actions.clone())));
                })
            },
            closing: Box::new(|| ()),
            search: Box::new(move || s.set(s.get() + 1)),
        });
        // 2 rows of 5: two pages
        grid.fill(apps.clone(), (2, 5), 0);
        let window = window(&grid.widget);
        let tile = |name: &str| with_text::<gtk::Button>(&grid.widget, name).unwrap_or_else(|| panic!("no tile {name}"));
        let is_there = |name: &str| with_text::<gtk::Button>(&grid.widget, name).is_some();
        let run = |name: &str, target: Option<glib::Variant>| {
            let (_, actions) = menu.take().expect("a menu");
            actions.activate_action(name, target.as_ref());
            settle(100);
        };
        let of = |app: &str| Folders::load(&file).of(&format!("org.x.{app}.desktop")).map(String::from);
        let is_open = || grid.open.borrow().clone();
        assert_eq!(grid.pages.n_pages(), 2);

        // an app on another: a folder of both, named after what they are
        drag(&tile("Chess"), &at(&tile("Go")));
        until("a folder", || is_there("Games"));
        assert!(!is_there("Chess") && !is_there("Go") && !grid.dragging.get());
        assert_eq!((of("Chess"), of("Go")), (Some("Games".into()), Some("Games".into())));
        // on itself, and let go where nothing takes it: nothing
        let mail = at(&tile("Mail"));
        hands(&[mail.clone(), "+1".into(), "640,400".into(), "w100".into(), mail.clone(), "w100".into(), mail, "w100".into(), "-1".into()]);
        settle(300);
        drag(&tile("Mail"), "640,795");
        assert_eq!(of("Mail"), None);
        // on the folder
        drag(&tile("Tetris"), &at(&tile("Games")));
        until("three in it", || of("Tetris").is_some());
        shot(&window, "grid");

        // look inside; beside it closes it, in it does not
        click(&tile("Games"), 1);
        assert_eq!(is_open().as_deref(), Some("Games"));
        assert!(is_there("Chess") && is_there("Go") && is_there("Tetris"));
        shot(&window, "folder");
        click(&grid.name.next_sibling().unwrap(), 2);
        hands(&[format!("640,{}", grid.card.compute_bounds(&window).unwrap().y() as i32 + 6), "+1".into(), "-1".into()]);
        assert!(is_open().is_some());
        let before = searched.get();
        hands(&["100,400".into(), "+1".into(), "-1".into()]);
        assert!(is_open().is_none() && searched.get() > before && !grid.around.is_visible());

        // drop one in the card: it stays; beside it: it is out
        click(&tile("Games"), 1);
        drag(&tile("Go"), &at(&grid.name));
        assert_eq!(of("Go").as_deref(), Some("Games"));
        drag(&tile("Go"), "100,400");
        until("it is out", || of("Go").is_none());
        assert_eq!(is_open().as_deref(), Some("Games"));

        // another name: press on it, type, press beside it
        click(&grid.name, 1);
        assert!(grid.name.is_editing());
        for k in ["A", "b"] {
            key(k);
        }
        hands(&["100,400".into(), "+1".into(), "-1".into()]);
        until("the new name", || of("Chess").is_some_and(|n| n != "Games"));
        let named = of("Chess").unwrap();
        assert!(is_open().is_none() && is_there(&named), "{named}");
        // from its menu, with Enter; Escape keeps the old one, then closes it
        click(&tile(&named), 3);
        run("rename", None);
        assert!(grid.name.is_editing());
        grid.name.set_text("Play_time");
        key("Return");
        until("named", || of("Chess").as_deref() == Some("Play_time"));
        click(&grid.name, 1);
        key("z");
        assert!(grid.escape());
        assert_eq!((is_open().as_deref(), grid.name.is_editing()), (Some("Play_time"), false));
        assert!(grid.escape() && is_open().is_none() && !grid.escape());
        click(&tile("Play_time"), 3);
        run("open", None);
        assert!(is_open().is_some());

        // the menu of an app in it, and of one that is not
        click(&tile("Tetris"), 3);
        run("leave-folder", None);
        assert_eq!((of("Tetris"), is_open().is_some()), (None, true));
        click(&tile("Chess"), 3);
        run("leave-folder", None);
        assert!(is_open().is_none() && !is_there("Play_time"), "an empty folder goes, also when it is open");
        click(&tile("Mail"), 3);
        run("new-folder", None);
        assert_eq!((is_open().as_deref(), grid.name.is_editing()), (Some("New Folder"), true));
        grid.close();
        click(&tile("Chess"), 3);
        let to = menu.borrow().as_ref().unwrap().0.item_link(0, "section").unwrap().item_link(0, "submenu").unwrap();
        assert_eq!(to.item_attribute_value(0, "label", None).and_then(|l| l.str().map(String::from)).as_deref(), Some("New Folder"));
        run("folder", Some("New Folder".to_variant()));
        assert_eq!(of("Chess").as_deref(), Some("New Folder"));
        click(&tile("New Folder"), 3);
        run("dissolve", None);
        assert_eq!((of("Chess"), of("Mail")), (None, None));

        // the other page: hold an app at the side; it stays there when a
        // folder is made
        let page = || grid.pages.position();
        let t = at(&tile("App10"));
        hands(&[t.clone(), "+1".into(), "640,300".into(), "1270,300".into(), "w1500".into(), "640,300".into(), "w300".into(), "-1".into()]);
        until("the second page", || page() == 1.0);
        // apps come and go while one is held: later
        let g = grid.clone();
        let all = apps.clone();
        glib::timeout_add_local_once(Duration::from_millis(500), move || {
            assert!(g.dragging.get());
            g.fill(all[..12].to_vec(), (2, 5), 0);
            assert!(g.stale.get());
        });
        hands(&[at(&tile("App19")), "+1".into(), "640,300".into(), "w900".into(), "-1".into()]);
        until("filled again", || !grid.stale.get() && !is_there("App19"));
        assert_eq!((page(), grid.pages.n_pages()), (1.0, 2));
        hands(&["400,300".into(), "+1".into(), "300,300".into(), "8,300".into(), "w100".into(), "-1".into()]);
        hands(&[at(&tile("App17")), "+1".into(), "300,300".into(), "8,300".into(), "w900".into(), "-1".into()]);
        until("the first page", || page() == 0.0);

        // a folder with more than fit on its sheet has pages of its own
        let many: Vec<String> = (10..20).map(|i| desktop(&format!("App{i}"))).collect();
        grid.fill(apps.clone(), (2, 5), 0);
        grid.change(|f| {
            f.create("Many", &many);
        });
        // laid out first
        settle(300);
        click(&tile("Many"), 1);
        settle(300);
        let square = grid.sheet.compute_bounds(&window).unwrap();
        assert_eq!((square.width(), square.height()), (SHEET as f32, SHEET as f32));
        assert_eq!((grid.inside.n_pages(), grid.inside.position()), (2, 0.0));
        shot(&window, "folder-pages");
        grid.turn(1);
        until("its second page", || grid.inside.position() == 1.0);
        assert_eq!(grid.pages.position(), 0.0);
        shot(&window, "folder-page-2");
        // the one on it goes, and the page with it
        click(&tile("App19"), 3);
        run("leave-folder", None);
        until("one page", || grid.inside.n_pages() == 1 && grid.inside.position() == 0.0);
        grid.close();
        grid.change(|f| f.dissolve("Many"));

        // fewer apps: a page less
        grid.fill(apps[..4].to_vec(), (2, 5), 0);
        assert_eq!(grid.pages.n_pages(), 1);
        // where nothing can be kept
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("in the way")).unwrap();
        grid.change(|f| {
            f.create("X", &["org.x.Go.desktop".into()]);
        });
        assert!(is_there("X"));
        window.destroy();
        std::fs::remove_dir_all(home).unwrap();
    }
}
