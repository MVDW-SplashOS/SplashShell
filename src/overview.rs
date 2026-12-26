//! The Activities overview, GNOME 47 style: a search field at the top, the
//! current workspace as a card in the middle (drawn by the background; its
//! windows arranged inside it by Wayfire's scale plugin) with the
//! neighbouring workspaces peeking in from the sides, the dash at the
//! bottom, and the app grid / search results.
//!
//! The overview is a full-screen layer-shell overlay. On the windows page
//! only the search field, the dash and the neighbour cards take input;
//! everything else passes through to scale, so clicking a window picks it.
//! The overview follows scale's state through IPC events: when scale ends
//! (a window was picked), the overview closes too.
//!
//! Workspaces: Wayfire has a fixed horizontal grid; like GNOME's dynamic
//! workspaces, the overview and the top bar show the workspaces in use plus
//! one empty one. Scrolling in the overview switches between them.
//!
//! The app grid is GNOME's: pages of 96px icons (rows x columns picked for
//! the screen's shape) with page dots, scrolled sideways, on the frosted
//! (blurred wallpaper) backdrop, with folders (appgrid.rs). Dash and grid icons have GNOME's menu on
//! right-click (New Window, Pin to Dash / Unpin, Quit); a middle-click opens
//! a new window. Sizes come from crate::layout (GNOME 47's numbers).

use crate::appgrid::{AppGrid, Hooks};
use crate::apps;
use crate::arriving;
use crate::folders;
use crate::found;
use crate::layout;
use crate::{iconscript, liveicon, sources, widgets};
use crate::motion::{ease_out_back, ease_out_cubic, Motion};
use crate::wayfire;
use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Windows,
    Apps,
    Search,
}

/// What the top bar and the background need to know about workspaces.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WorkspaceView {
    pub current: i64,
    pub shown: i64,
}

type Listener<T> = RefCell<Vec<Box<dyn Fn(T)>>>;

/// The dash and the search field glide in; shorter than the card's
/// animation (wayfire.ini), so they are usable before it ends.
const ENTER_MS: u32 = 280;

pub struct Overview {
    pub window: gtk::ApplicationWindow,
    backdrop: gtk::Overlay,
    backdrop_picture: gtk::Picture,
    search: gtk::SearchEntry,
    search_motion: Motion,
    stack: gtk::Stack,
    dash: gtk::Box,
    dash_motion: Motion,
    dash_items: RefCell<Vec<Motion>>,
    /// the dash's apps in order with their windows (Super+1..9)
    dash_apps: RefCell<Vec<(gio::AppInfo, Vec<u64>)>>,
    /// What the dash shows (app ids, running windows, icon size): rebuilt
    /// only when that changes - a dash menu is an xdg popup, whose mapping
    /// is a view-mapped event too, and a rebuild would destroy it
    dash_key: RefCell<Option<DashKey>>,
    /// The open right-click menu of a dash icon or app tile: closed and
    /// detached before its icon is rebuilt (a popover outliving its parent
    /// crashes GTK)
    app_menu: RefCell<Option<gtk::PopoverMenu>>,
    peek_left: gtk::Button,
    peek_right: gtk::Button,
    results: gtk::FlowBox,
    /// files, below the apps
    files: Rc<found::Files>,
    /// the app grid is filled (again) when it is next shown
    grid_stale: Cell<bool>,
    grid: Rc<AppGrid>,
    /// the screen's height (dash icon size, margins)
    screen: Cell<(i32, i32)>,
    /// keeps telling us about installed / removed apps
    _app_monitor: gio::AppInfoMonitor,
    /// an input region update waits for the frame's layout
    layout_queued: Cell<bool>,
    pub open: Cell<bool>,
    page: Cell<Page>,
    scale_active: Cell<bool>,
    views: RefCell<Vec<wayfire::View>>,
    workspaces: Cell<Option<wayfire::Workspaces>>,
    /// what the top bar shows, as of the last refresh_workspaces
    ws_view: Cell<WorkspaceView>,
    /// splash-overview plugin loaded (else: scale + shell-drawn cards)
    plugin: bool,
    on_open: Listener<bool>,
    on_workspaces: Listener<WorkspaceView>,
    /// the opening animation of the dash and the search field
    entering: RefCell<Option<adw::TimedAnimation>>,
}

impl Overview {
    pub fn new(app: &adw::Application, monitor: &gdk::Monitor) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app);
        window.add_css_class("overview-window");
        window.init_layer_shell();
        window.set_namespace(Some("splash-overview"));
        window.set_layer(Layer::Overlay);
        window.set_monitor(Some(monitor));
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            window.set_anchor(edge, true);
        }
        // full screen, so its coordinates match the background's; the top
        // bar stays clickable because it is never in the input region
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::Exclusive);
        // a monitor unplugged under it: hidden, not destroyed (set_monitor)
        window.set_hide_on_close(true);

        let search = gtk::SearchEntry::builder()
            .placeholder_text("Type to search")
            .width_request(layout::SEARCH_WIDTH)
            .halign(gtk::Align::Center)
            .build();
        search.add_css_class("pill");
        let search_motion = Motion::new(&search);
        search_motion.set_halign(gtk::Align::Center);
        search_motion.set_valign(gtk::Align::Start);

        // ---- pages ------------------------------------------------------
        let windows_page = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let grid = AppGrid::new(folders::path());

        let results = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .max_children_per_line(8)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Center)
            .build();
        results.add_css_class("app-grid");
        let files = found::Files::new();
        let all_results = gtk::Box::new(gtk::Orientation::Vertical, 24);
        all_results.append(&results);
        all_results.append(&files.widget);
        let results_scroll = gtk::ScrolledWindow::builder()
            .child(&all_results)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(200)
            .vexpand(true)
            .build();
        stack.add_named(&windows_page, Some("windows"));
        stack.add_named(&grid.widget, Some("apps"));
        stack.add_named(&results_scroll, Some("search"));

        // ---- dash --------------------------------------------------------
        let dash = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dash.add_css_class("dash");
        let dash_motion = Motion::new(&dash);
        dash_motion.set_halign(gtk::Align::Center);
        dash_motion.set_valign(gtk::Align::End);

        // ---- neighbour workspace cards (click to switch) -----------------
        let peek_left = gtk::Button::new();
        let peek_right = gtk::Button::new();
        for (b, align) in [(&peek_left, gtk::Align::Start), (&peek_right, gtk::Align::End)] {
            b.add_css_class("peek");
            b.set_halign(align);
            b.set_valign(gtk::Align::Start);
            b.set_visible(false);
        }

        // frosted backdrop (app grid / search) under the content: the
        // blurred wallpaper (set_backdrop) and a tint; solid until the blur
        // is ready
        let backdrop_picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .build();
        let tint = gtk::Box::new(gtk::Orientation::Vertical, 0);
        tint.add_css_class("overview-glass");
        let backdrop = gtk::Overlay::new();
        backdrop.set_child(Some(&backdrop_picture));
        backdrop.add_overlay(&tint);
        backdrop.add_css_class("overview-backdrop");
        backdrop.add_css_class("solid");

        let root = gtk::Overlay::new();
        root.set_child(Some(&backdrop));
        root.add_overlay(&stack);
        root.add_overlay(&peek_left);
        root.add_overlay(&peek_right);
        root.add_overlay(&search_motion);
        root.add_overlay(&dash_motion);
        window.set_child(Some(&root));

        let this = Rc::new(Overview {
            window: window.clone(),
            backdrop,
            backdrop_picture,
            search: search.clone(),
            search_motion,
            stack,
            dash,
            dash_motion,
            dash_items: RefCell::default(),
            dash_apps: RefCell::default(),
            dash_key: RefCell::default(),
            app_menu: RefCell::default(),
            peek_left: peek_left.clone(),
            peek_right: peek_right.clone(),
            results,
            files,
            grid_stale: Cell::new(true),
            grid,
            screen: Cell::new((monitor.geometry().width(), monitor.geometry().height())),
            _app_monitor: gio::AppInfoMonitor::get(),
            layout_queued: Cell::new(false),
            open: Cell::new(false),
            page: Cell::new(Page::Windows),
            scale_active: Cell::new(false),
            views: RefCell::default(),
            workspaces: Cell::new(None),
            ws_view: Cell::new(WorkspaceView { current: 0, shown: 1 }),
            plugin: wayfire::overview::available(),
            on_open: RefCell::default(),
            on_workspaces: RefCell::default(),
            entering: RefCell::default(),
        });

        {
            let (tile, menu, closing, search) = (Rc::downgrade(&this), Rc::downgrade(&this), Rc::downgrade(&this), search.clone());
            this.grid.set_hooks(Hooks {
                tile: Box::new(move |app| tile.upgrade().map(|this| this.app_tile(app)).unwrap_or_default()),
                menu: Box::new(move |at, items, actions| {
                    if let Some(this) = menu.upgrade() {
                        this.show_menu(at, items, actions);
                    }
                }),
                closing: Box::new(move || {
                    if let Some(this) = closing.upgrade() {
                        this.close_app_menu();
                    }
                }),
                search: Box::new(move || {
                    search.grab_focus();
                }),
            });
        }
        {
            let (done, menu, closing) = (Rc::downgrade(&this), Rc::downgrade(&this), Rc::downgrade(&this));
            this.files.set_hooks(found::Hooks {
                done: Box::new(move || {
                    if let Some(this) = done.upgrade() {
                        this.close(true);
                    }
                }),
                menu: Box::new(move |at, path| {
                    if let Some(this) = menu.upgrade() {
                        this.show_file_menu(at, path);
                    }
                }),
                closing: Box::new(move || {
                    if let Some(this) = closing.upgrade() {
                        this.close_app_menu();
                    }
                }),
            });
        }
        {
            let this = this.clone();
            peek_left.connect_clicked(move |_| this.switch_workspace_by(-1));
        }
        {
            let this = this.clone();
            peek_right.connect_clicked(move |_| this.switch_workspace_by(1));
        }
        {
            let this = this.clone();
            search.connect_search_changed(move |s| {
                let text = s.text();
                if text.is_empty() {
                    this.files.ask("", false);
                    if this.page.get() == Page::Search {
                        this.set_page(Page::Windows);
                    }
                } else {
                    this.show_results(&text);
                }
            });
        }
        {
            // Enter launches the first result
            let this = this.clone();
            search.connect_activate(move |_| {
                if let Some(app) = apps::search(&this.search.text()).into_iter().next() {
                    this.launch(&app);
                } else {
                    this.files.enter(&this.search.text());
                }
            });
        }
        {
            let this = this.clone();
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    // an open folder, or its name being typed
                    if this.page.get() == Page::Apps && this.grid.escape() {
                        return glib::Propagation::Stop;
                    }
                    match this.page.get() {
                        Page::Windows => this.close(true),
                        _ => {
                            this.search.set_text("");
                            this.set_page(Page::Windows);
                        }
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            window.add_controller(keys);
        }
        {
            let this = this.clone();
            window.connect_map(move |_| this.update_layout_soon());
        }
        {
            // GNOME: scrolling in the overview switches workspaces (the app
            // grid's pages scroll themselves)
            let this = Rc::downgrade(&this);
            let scroll = gtk::EventControllerScroll::new(
                gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE,
            );
            scroll.connect_scroll(move |_, dx, dy| {
                let Some(this) = this.upgrade() else { return glib::Propagation::Proceed };
                if this.page.get() != Page::Windows {
                    return glib::Propagation::Proceed;
                }
                let d = if dy.abs() >= dx.abs() { dy } else { dx };
                if d != 0.0 {
                    this.switch_workspace_by(if d > 0.0 { 1 } else { -1 });
                }
                glib::Propagation::Stop
            });
            window.add_controller(scroll);
        }
        {
            // a queued update dies with the frame clock
            let this = Rc::downgrade(&this);
            window.connect_unrealize(move |_| {
                if let Some(this) = this.upgrade() {
                    this.layout_queued.set(false);
                }
            });
        }
        {
            // apps installed or removed (Flatpak): the grid is refilled
            // when it is next shown, the dash right away
            let weak = Rc::downgrade(&this);
            this._app_monitor.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.grid_stale.set(true);
                    if this.open.get() && this.page.get() == Page::Apps {
                        this.build_grid();
                    }
                    // names and icons may have changed too
                    this.dash_key.replace(None);
                    this.rebuild_dash();
                }
            });
        }

        this.apply_metrics();
        this.refresh_views();
        this.refresh_workspaces();
        this.rebuild_dash();
        this
    }

    /// Margins and sizes for the current screen size (GNOME's layout).
    fn apply_metrics(&self) {
        let (w, h) = self.screen.get();
        self.search_motion.set_margin_top(layout::SEARCH_TOP);
        let area = layout::grid_area(w, h);
        self.stack.set_margin_top(area.y as i32);
        self.stack.set_margin_bottom((h as f32 - area.y - area.h).max(0.0) as i32);
        self.dash_motion.set_margin_bottom(layout::DASH_BOTTOM);
    }

    /// The frosted backdrop of the app grid and search: the blurred
    /// wallpaper.
    pub fn set_backdrop(&self, texture: &gdk::Texture) {
        self.backdrop_picture.set_paintable(Some(texture));
        self.backdrop.remove_css_class("solid");
    }

    /// Does the splash-overview plugin draw the workspace cards?
    pub fn uses_plugin(&self) -> bool {
        self.plugin
    }

    /// Move to `monitor` (the primary changed); an open overview closes.
    pub fn set_monitor(self: &Rc<Self>, monitor: &gdk::Monitor) {
        self.close(true);
        self.window.set_monitor(Some(monitor));
        let g = monitor.geometry();
        if self.screen.replace((g.width(), g.height())) != (g.width(), g.height()) {
            self.apply_metrics();
            self.grid_stale.set(true);
            self.rebuild_dash();
        }
        self.refresh_workspaces();
    }

    pub fn connect_open(&self, f: impl Fn(bool) + 'static) {
        self.on_open.borrow_mut().push(Box::new(f));
    }

    pub fn connect_workspaces(&self, f: impl Fn(WorkspaceView) + 'static) {
        self.on_workspaces.borrow_mut().push(Box::new(f));
    }

    // ---- state -----------------------------------------------------------

    pub fn toggle(self: &Rc<Self>) {
        if self.open.get() {
            self.close(true);
        } else {
            self.open_page(Page::Windows);
        }
    }

    /// Three-finger swipe up (GNOME): desktop -> overview -> app grid.
    pub fn gesture_up(self: &Rc<Self>) {
        if !self.open.get() {
            self.open_page(Page::Windows);
        } else if self.page.get() == Page::Windows {
            self.set_page(Page::Apps);
        }
    }

    /// Three-finger swipe down: app grid -> overview -> desktop.
    pub fn gesture_down(self: &Rc<Self>) {
        if !self.open.get() {
            return;
        }
        if self.page.get() == Page::Windows {
            self.close(true);
        } else {
            self.search.set_text("");
            self.set_page(Page::Windows);
        }
    }

    /// Alt+F2 / the search: the overview with the search field focused.
    pub fn open_search(self: &Rc<Self>) {
        if !self.open.get() {
            self.open_page(Page::Windows);
        }
        self.search.grab_focus();
    }

    /// Super+1..9 (GNOME): open the dash's n-th app, or focus its window.
    pub fn activate_dash(self: &Rc<Self>, n: usize) {
        if !self.open.get() {
            // the dash's apps without showing it
            self.refresh_views();
            self.rebuild_dash();
        }
        let entry = self.dash_apps.borrow().get(n.wrapping_sub(1)).cloned();
        let Some((app, running)) = entry else { return };
        // the focus first: the window is in front while the overview closes
        if let Some(id) = running.first() {
            wayfire::focus_view(*id);
        }
        self.close(true);
        if running.is_empty() {
            apps::launch(&app);
        }
    }

    pub fn toggle_apps(self: &Rc<Self>) {
        if self.open.get() && self.page.get() == Page::Apps {
            self.close(true);
        } else {
            self.open_page(Page::Apps);
        }
    }

    pub fn open_page(self: &Rc<Self>, page: Page) {
        let opened = !self.open.get();
        if opened {
            self.open.set(true);
            self.refresh_views();
            self.refresh_workspaces();
            self.rebuild_dash();
            self.search.set_text("");
            self.window.set_visible(true);
            self.window.present();
            self.start_scale();
            for f in self.on_open.borrow().iter() {
                f(true);
            }
        }
        self.set_page(page);
        self.search.grab_focus();
        if opened {
            self.enter();
        }
    }

    /// Hide the overview; `end_scale` also ends scale if it is running.
    pub fn close(&self, end_scale: bool) {
        if !self.open.get() {
            return;
        }
        self.open.set(false);
        self.grid.close();
        self.window.set_visible(false);
        if end_scale && self.scale_active.get() {
            self.scale_active.set(false);
            if self.plugin {
                wayfire::overview::close();
            } else {
                wayfire::toggle_scale();
            }
        }
        // the answers to come are for nobody
        self.files.ask("", false);
        for f in self.on_open.borrow().iter() {
            f(false);
        }
    }

    /// Let scale arrange the windows of the current workspace (if any).
    fn start_scale(&self) {
        if self.scale_active.get() {
            return;
        }
        if self.plugin {
            // the plugin shows the cards even without windows
            self.scale_active.set(true);
            wayfire::overview::open();
            return;
        }
        let Some(ws) = self.workspaces.get() else { return };
        let on_current = self
            .views
            .borrow()
            .iter()
            .filter(|v| on_output(v, &ws))
            .any(|v| v.center_x >= 0.0 && v.center_x < ws.output_width);
        if on_current {
            self.scale_active.set(true);
            wayfire::toggle_scale();
        }
    }

    fn set_page(self: &Rc<Self>, page: Page) {
        if page == Page::Apps {
            self.build_grid();
        }
        self.grid.close();
        self.page.set(page);
        self.stack.set_visible_child_name(match page {
            Page::Windows => "windows",
            Page::Apps => "apps",
            Page::Search => "search",
        });
        if page == Page::Windows {
            self.backdrop.remove_css_class("dimmed");
        } else {
            self.backdrop.add_css_class("dimmed");
        }
        self.update_layout_soon();
    }

    /// Wayfire events: scale's state, window and workspace changes.
    pub fn on_event(self: &Rc<Self>, event: &serde_json::Value) {
        match event["event"].as_str() {
            // the overview of another output (its own binding) is not ours
            Some("plugin-activation-state-changed")
                if event["plugin"] == if self.plugin { "splash-overview" } else { "scale" }
                    && wayfire::output().is_none_or(|ours| event["output"].as_u64() == Some(ours)) =>
            {
                let active = event["state"].as_bool().unwrap_or(false);
                // Events arrive asynchronously: closing and reopening quickly
                // (--apps, then --overview) delivers the old "inactive" after
                // the new open, which would hide the overview just opened.
                // Only act on an event that still describes the plugin.
                if self.plugin && wayfire::overview::info().is_some_and(|now| now.active != active) {
                    return;
                }
                self.scale_active.set(active);
                if active && !self.open.get() {
                    // scale started by its own binding: show the overview too
                    self.open_page(Page::Windows);
                } else if !active && self.open.get() && self.page.get() == Page::Windows {
                    // a window was picked (or scale was dismissed)
                    self.close(false);
                }
            }
            Some("wset-workspace-changed") | Some("view-workspace-changed") => {
                self.refresh_views();
                self.refresh_workspaces();
            }
            Some("view-mapped") | Some("view-unmapped") | Some("view-app-id-changed") => {
                self.refresh_views();
                self.refresh_workspaces();
                self.rebuild_dash();
                // the plugin resizes the workspace grid right after
                let this = self.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                    this.refresh_workspaces();
                });
            }
            _ => {}
        }
    }

    fn refresh_views(&self) {
        *self.views.borrow_mut() = wayfire::list_views();
    }

    // ---- workspaces ---------------------------------------------------------

    fn refresh_workspaces(self: &Rc<Self>) {
        let Some(ws) = wayfire::workspaces() else { return };
        self.workspaces.set(Some(ws));
        let view = self.compute_workspace_view(ws);
        self.ws_view.set(view);
        for f in self.on_workspaces.borrow().iter() {
            f(view);
        }
        self.update_layout_soon();
    }

    /// The workspaces in use plus one empty one, like GNOME's dynamic
    /// workspaces (within Wayfire's fixed grid).
    fn compute_workspace_view(&self, ws: wayfire::Workspaces) -> WorkspaceView {
        if self.plugin {
            // dynamic workspaces: the plugin keeps used + one empty
            if let Some(info) = wayfire::overview::info() {
                return WorkspaceView { current: info.current, shown: info.count.max(1) };
            }
        }
        let last_used = self
            .views
            .borrow()
            .iter()
            .filter(|v| on_output(v, &ws))
            .map(|v| ws.current + (v.center_x / ws.output_width).floor() as i64)
            .fold(ws.current, i64::max);
        WorkspaceView {
            current: ws.current,
            shown: (last_used + 2).min(ws.count).max(1),
        }
    }

    pub fn switch_workspace_by(self: &Rc<Self>, delta: i64) {
        // fresh: the plugin may have just grown or shrunk the grid
        self.refresh_workspaces();
        let Some(ws) = self.workspaces.get() else { return };
        let view = self.ws_view.get();
        let target = (ws.current + delta).clamp(0, view.shown - 1);
        self.switch_workspace(target);
    }

    pub fn switch_workspace(self: &Rc<Self>, target: i64) {
        let Some(ws) = self.workspaces.get() else { return };
        if target == ws.current || target < 0 || target >= ws.count {
            return;
        }
        if self.plugin {
            // the plugin slides between the cards itself
            wayfire::set_workspace(&ws, target);
        } else if self.scale_active.get() {
            // scale holds the output: end it, switch, arrange the new one
            self.scale_active.set(false);
            wayfire::toggle_scale();
            wayfire::set_workspace(&ws, target);
            let this = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(350), move || {
                if this.open.get() && this.page.get() == Page::Windows {
                    this.refresh_views();
                    this.start_scale();
                }
            });
        } else {
            wayfire::set_workspace(&ws, target);
        }
        self.refresh_workspaces();
    }

    // ---- layout + input region ------------------------------------------------

    /// Update the input region once the next frame is laid out. (Not from
    /// a tick callback: those run before the frame's layout, so a dash that
    /// just got new icons - or a window just mapped - still had its old
    /// size, or none, and the region missed parts of it.)
    fn update_layout_soon(self: &Rc<Self>) {
        // not realized yet: connect_map comes back here
        if self.window.frame_clock().is_none() || self.layout_queued.replace(true) {
            return;
        }
        let this = self.clone();
        self.after_frame(move || {
            this.layout_queued.set(false);
            this.update_layout();
        });
    }

    /// Do `f` once, when the next frame is drawn.
    pub fn after_frame(&self, f: impl Fn() + 'static) {
        let Some(clock) = self.window.frame_clock() else { return };
        let handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
        let h = handler.clone();
        handler.set(Some(clock.connect_after_paint(move |clock| {
            if let Some(id) = h.take() {
                clock.disconnect(id);
            }
            f();
        })));
        clock.request_phase(gdk::FrameClockPhase::AFTER_PAINT);
    }

    fn update_layout(&self) {
        let (w, h) = (self.window.width(), self.window.height());
        if w <= 0 || h <= 0 {
            return;
        }
        let card = layout::card(w, h, false);
        let gap = layout::card_gap(w, card);
        let view = self.ws_view.get();
        let windows = self.page.get() == Page::Windows;

        // neighbour cards: the visible slice beside the current card
        let left_w = (card.x - gap).max(0.0) as i32;
        let right_x = (card.x + card.w + gap) as i32;
        // with the plugin, clicking a neighbour card is handled by it
        let peeks = windows && !self.plugin;
        self.peek_left.set_visible(peeks && view.current > 0 && left_w > 0);
        self.peek_right.set_visible(peeks && view.current + 1 < view.shown && right_x < w);
        for b in [&self.peek_left, &self.peek_right] {
            b.set_margin_top(card.y as i32);
            b.set_size_request(left_w.max(1), card.h as i32);
        }

        let Some(surface) = self.window.surface() else { return };
        let rects: Vec<cairo::RectangleInt> = if windows {
            [
                self.search_motion.upcast_ref::<gtk::Widget>(),
                self.dash_motion.upcast_ref(),
                self.peek_left.upcast_ref(),
                self.peek_right.upcast_ref(),
            ]
            .iter()
            .filter(|wd| wd.is_visible())
            .filter_map(|wd| wd.compute_bounds(&self.window))
            .map(|b| {
                cairo::RectangleInt::new(
                    b.x() as i32,
                    b.y() as i32,
                    b.width().ceil() as i32,
                    b.height().ceil() as i32,
                )
            })
            .collect()
        } else {
            // everything but the top bar
            vec![cairo::RectangleInt::new(0, layout::BAR_HEIGHT, w, h - layout::BAR_HEIGHT)]
        };
        surface.set_input_region(&cairo::Region::create_rectangles(&rects));
    }

    // ---- dash ---------------------------------------------------------------

    fn rebuild_dash(self: &Rc<Self>) {
        let views = self.views.borrow().clone();
        let favorites: Vec<gio::AppInfo> = apps::favorites().into_iter().map(|a| a.upcast()).collect();
        // running apps that are not favorites, after a separator
        let mut others: Vec<gio::AppInfo> = Vec::new();
        let mut installed: Option<Vec<gio::AppInfo>> = None;
        for v in &views {
            if favorites.iter().chain(others.iter()).any(|a| apps::matches(a, &v.app_id)) {
                continue;
            }
            let installed = installed.get_or_insert_with(apps::all);
            if let Some(app) = installed.iter().find(|a| apps::matches(a, &v.app_id)) {
                others.push(app.clone());
            }
        }

        let running = |app: &gio::AppInfo| -> Vec<u64> {
            let mut own: Vec<_> = views.iter().filter(|v| apps::matches(app, &v.app_id)).collect();
            // a minimized window first: the others can be picked in the overview
            own.sort_by_key(|v| !v.minimized);
            own.iter().map(|v| v.id).collect()
        };
        let key = DashKey {
            favorites: favorites.iter().map(|a| (app_key(a), running(a))).collect(),
            others: others.iter().map(|a| (app_key(a), running(a))).collect(),
            icon_size: self.dash_icon_size(),
        };
        if self.dash_key.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.dash_key.borrow_mut() = Some(key);
        self.close_app_menu();
        while let Some(c) = self.dash.first_child() {
            self.dash.remove(&c);
        }

        let mut items = Vec::new();
        let mut dash_apps = Vec::new();
        let mut add = |this: &Rc<Self>, app: &gio::AppInfo| {
            let running = running(app);
            dash_apps.push((app.clone(), running.clone()));
            let item = this.dash_item(app, running);
            this.dash.append(&item);
            items.push(item);
        };
        for app in &favorites {
            add(self, app);
        }
        if !others.is_empty() {
            let sep = gtk::Separator::new(gtk::Orientation::Vertical);
            sep.add_css_class("dash-separator");
            self.dash.append(&sep);
            for app in &others {
                add(self, app);
            }
        }

        *self.dash_apps.borrow_mut() = dash_apps;
        let show_apps = gtk::Button::builder()
            .child(&gtk::Image::builder()
                .icon_name("view-app-grid-symbolic")
                .pixel_size(self.dash_icon_size() / 2)
                .width_request(self.dash_icon_size())
                .height_request(self.dash_icon_size())
                .build())
            .build();
        show_apps.add_css_class("dash-item");
        show_apps.add_css_class("show-apps");
        show_apps.set_tooltip_text(Some("Show Apps"));
        {
            let this = self.clone();
            show_apps.connect_clicked(move |_| {
                if this.page.get() == Page::Apps {
                    this.set_page(Page::Windows);
                } else {
                    this.set_page(Page::Apps);
                }
            });
        }
        let show_motion = Motion::new(&show_apps);
        self.dash.append(&show_motion);
        items.push(show_motion);
        *self.dash_items.borrow_mut() = items;
        self.update_layout_soon();
    }

    fn dash_icon_size(&self) -> i32 {
        layout::dash_icon_size(self.screen.get().1)
    }

    fn dash_item(self: &Rc<Self>, app: &gio::AppInfo, running: Vec<u64>) -> Motion {
        let image = liveicon::app_icon(app, self.dash_icon_size());
        let button = gtk::Button::builder().child(&image).build();
        button.add_css_class("dash-item");
        button.set_tooltip_text(Some(&app.display_name()));

        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("running-dot");
        dot.set_halign(gtk::Align::Center);
        dot.set_valign(gtk::Align::End);
        dot.set_can_target(false);
        dot.set_visible(!running.is_empty());

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&button));
        overlay.add_overlay(&dot);

        self.add_app_menu(&button, app, running.clone());
        let this = self.clone();
        let app = app.clone();
        button.connect_clicked(move |_| {
            if let Some(id) = running.first() {
                // the focus first, see activate_dash
                wayfire::focus_view(*id);
                this.close(true);
            } else {
                this.launch(&app);
            }
        });
        Motion::new(&overlay)
    }

    /// GNOME's app icon menu on right-click (New Window, Pin to Dash /
    /// Unpin, Quit) and a new window on middle-click.
    fn add_app_menu(self: &Rc<Self>, widget: &gtk::Button, app: &gio::AppInfo, running: Vec<u64>) {
        let middle = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_MIDDLE).build();
        {
            let (this, app) = (self.clone(), app.clone());
            middle.connect_released(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                this.launch(&app);
            });
        }
        widget.add_controller(middle);

        let right = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        let (this, app) = (Rc::downgrade(self), app.clone());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let (Some(this), Some(widget)) = (this.upgrade(), g.widget()) else { return };
            this.show_app_menu(&widget, &app, &running);
        });
        widget.add_controller(right);
    }

    fn show_app_menu(self: &Rc<Self>, widget: &gtk::Widget, app: &gio::AppInfo, running: &[u64]) {
        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let add = |name: &str, label: &str, f: Box<dyn Fn()>| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| f());
            actions.add_action(&action);
            menu.append(Some(label), Some(&format!("app.{name}")));
        };
        let away = arriving::stands_for(app);
        if let Some((id, state)) = &away {
            let wishes: &[(&str, &str)] = match state {
                arriving::State::Installing(_) => &[("show", "Show in Store"), ("stop", "Stop Installing")],
                arriving::State::Offloaded => &[("restore", "Download"), ("show", "Show in Store"), ("uninstall", "Uninstall…")],
            };
            for (what, label) in wishes {
                let (this, id, app) = (self.clone(), id.clone(), app.clone());
                add(what, label, Box::new(move || this.ask_store(what, &id, &app)));
            }
        } else {
            let (this, app) = (self.clone(), app.clone());
            add("new-window", if running.is_empty() { "Open" } else { "New Window" }, Box::new(move || this.launch(&app)));
        }
        let pinned = apps::is_favorite(app);
        {
            let (this, app) = (Rc::downgrade(self), app.clone());
            add(
                "pin",
                if pinned { "Unpin" } else { "Pin to Dash" },
                Box::new(move || {
                    apps::set_favorite(&app, !pinned);
                    if let Some(this) = this.upgrade() {
                        this.rebuild_dash();
                    }
                }),
            );
        }
        // what its live icon may know
        let source = app.downcast_ref::<gio::DesktopAppInfo>().and_then(iconscript::find);
        if let Some((source, script)) = source.and_then(|s| s.script().map(|script| (s, script))) {
            for (what, label, allowed) in sources::private(&source.id, &script.needs) {
                let id = source.id.clone();
                add(what, &widgets::permission(label, allowed), Box::new(move || sources::set_allowed(&id, what, !allowed)));
            }
        }
        if widget.has_css_class("app-tile") {
            self.grid.extend_menu(app, &menu, &actions);
        }
        if let Some(id) = arriving::from_store(app).filter(|_| away.is_none()) {
            let store = gio::Menu::new();
            for (what, label) in [("offload", "Offload App"), ("uninstall", "Uninstall…")] {
                let (this, id, app) = (self.clone(), id.clone(), app.clone());
                let action = gio::SimpleAction::new(what, None);
                action.connect_activate(move |_, _| this.ask_store(what, &id, &app));
                actions.add_action(&action);
                store.append(Some(label), Some(&format!("app.{what}")));
            }
            menu.append_section(None, &store);
        }
        if !running.is_empty() {
            let ids = running.to_vec();
            let quit = gio::Menu::new();
            quit.append(Some("Quit"), Some("app.quit"));
            let action = gio::SimpleAction::new("quit", None);
            action.connect_activate(move |_, _| ids.iter().for_each(|id| wayfire::close_view(*id)));
            actions.add_action(&action);
            menu.append_section(None, &quit);
        }
        self.show_menu(widget, &menu, &actions);
    }

    fn show_menu(self: &Rc<Self>, widget: &gtk::Widget, menu: &gio::Menu, actions: &gio::SimpleActionGroup) {
        let popover = gtk::PopoverMenu::from_model(Some(menu));
        popover.add_css_class("dash-menu");
        popover.insert_action_group("app", Some(actions));
        self.close_app_menu();
        popover.set_parent(widget);
        popover.set_position(gtk::PositionType::Top);
        // a popover must leave its parent before the parent goes (the dash
        // is rebuilt often); after its action ran, hence the idle
        let this = Rc::downgrade(self);
        popover.connect_closed(move |p| {
            let (p, this) = (p.clone(), this.clone());
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    let mut menu = this.app_menu.borrow_mut();
                    if menu.as_ref() == Some(&p) {
                        *menu = None;
                    }
                }
                if p.parent().is_some() {
                    p.unparent();
                }
            });
        });
        *self.app_menu.borrow_mut() = Some(popover.clone());
        popover.popup();
    }

    /// Close and detach the open app menu, if any.
    fn close_app_menu(&self) {
        let Some(menu) = self.app_menu.take() else { return };
        menu.popdown();
        if menu.parent().is_some() {
            menu.unparent();
        }
    }

    // ---- app grid and search ------------------------------------------------

    fn app_tile(self: &Rc<Self>, app: &gio::AppInfo) -> gtk::Button {
        let image = liveicon::app_icon(app, 96);
        let label = gtk::Label::builder()
            .label(app.display_name())
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(14)
            .justify(gtk::Justification::Center)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&image);
        content.append(&label);
        let button = gtk::Button::builder()
            .child(&content)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("app-tile");
        let running: Vec<u64> = self
            .views
            .borrow()
            .iter()
            .filter(|v| apps::matches(app, &v.app_id))
            .map(|v| v.id)
            .collect();
        self.add_app_menu(&button, app, running);
        let this = self.clone();
        let app = app.clone();
        button.connect_clicked(move |_| this.launch(&app));
        button
    }

    fn build_grid(self: &Rc<Self>) {
        if !self.grid_stale.replace(false) {
            return;
        }
        let (w, h) = self.screen.get();
        let mode = layout::grid_mode(layout::grid_area(w, h));
        self.grid.fill(apps::all(), mode, layout::grid_side(w, mode.1));
    }

    fn show_results(self: &Rc<Self>, query: &str) {
        while let Some(c) = self.results.first_child() {
            self.results.remove(&c);
        }
        let found: Vec<gio::AppInfo> = apps::search(query).into_iter().take(if found::available() { 8 } else { 24 }).collect();
        self.results.set_max_children_per_line(columns(found.len()));
        for app in &found {
            self.results.append(&self.app_tile(app));
        }
        self.results.set_visible(!found.is_empty());
        self.files.ask(query, !found.is_empty());
        if self.page.get() != Page::Search {
            self.set_page(Page::Search);
        }
    }

    fn show_file_menu(self: &Rc<Self>, widget: &gtk::Widget, path: &std::path::Path) {
        let (actions, menu) = (gio::SimpleActionGroup::new(), gio::Menu::new());
        let action = gio::SimpleAction::new("folder", None);
        let (this, file) = (Rc::downgrade(self), gio::File::for_path(path));
        action.connect_activate(move |_, _| {
            gtk::FileLauncher::new(Some(&file)).open_containing_folder(None::<&gtk::Window>, gio::Cancellable::NONE, |r| {
                if let Err(e) = r {
                    eprintln!("splash-shell: cannot show the folder: {e}");
                }
            });
            if let Some(this) = this.upgrade() {
                this.close(true);
            }
        });
        actions.add_action(&action);
        menu.append(Some("Show in Folder"), Some("app.folder"));
        self.show_menu(widget, &menu, &actions);
    }

    /// What opens a window of the Store closes the overview; the rest is seen
    /// here.
    fn ask_store(self: &Rc<Self>, what: &str, id: &str, app: &gio::AppInfo) {
        if ["show", "uninstall"].contains(&what) {
            self.close(true);
        }
        arriving::ask(what, id, &app.display_name());
    }

    fn launch(self: &Rc<Self>, app: &gio::AppInfo) {
        match arriving::stands_for(app) {
            Some((id, arriving::State::Offloaded)) => return self.ask_store("restore", &id, app),
            Some((id, _)) => return self.ask_store("show", &id, app),
            None => {}
        }
        self.close(true);
        apps::launch(app);
    }

    /// The dash rises and the search field drops into place while the
    /// workspace card shrinks (the plugin's animation).
    fn enter(&self) {
        let (dash, search) = (self.dash_motion.clone(), self.search_motion.clone());
        let target = adw::CallbackAnimationTarget::new(move |v| {
            let left = 1.0 - v as f32;
            dash.set(0.0, 40.0 * left, 1.0, v);
            search.set(0.0, -16.0 * left, 1.0, v);
        });
        let anim = adw::TimedAnimation::new(&self.dash_motion, 0.0, 1.0, ENTER_MS, target);
        anim.set_easing(adw::Easing::EaseOutCubic);
        anim.play();
        self.entering.replace(Some(anim));
    }

    // ---- login intro --------------------------------------------------------

    /// The first overview after login: the dash icons fly in from below the
    /// screen one after another, the search field fades in.
    pub fn intro(self: &Rc<Self>, delay_ms: u32) {
        self.open_page(Page::Windows);
        if let Some(a) = self.entering.take() {
            a.skip(); // the intro has its own
        }
        let items = self.dash_items.borrow().clone();
        let n = items.len().max(1) as f64;
        let screen_h = self.window.height().max(800) as f32;
        for item in &items {
            item.set(0.0, screen_h, 0.5, 0.0);
        }
        self.dash_motion.set_opacity(0.0);
        self.search_motion.set(0.0, -20.0, 1.0, 0.0);

        let dash_motion = self.dash_motion.clone();
        let search_motion = self.search_motion.clone();
        let total = 1300.0;
        let target = adw::CallbackAnimationTarget::new(move |t| {
            let ms = t * total;
            // dash backdrop first, then each icon with a 70 ms stagger
            dash_motion.set_opacity(ease_out_cubic((ms - 150.0) / 350.0));
            for (i, item) in items.iter().enumerate() {
                let start = 200.0 + i as f64 * (520.0 / n).min(70.0);
                let p = ((ms - start) / 650.0).clamp(0.0, 1.0);
                let e = ease_out_back(p);
                item.set(
                    0.0,
                    screen_h * (1.0 - e as f32),
                    0.5 + 0.5 * e as f32,
                    ease_out_cubic(p * 1.6),
                );
            }
            let s = ease_out_cubic((ms - 450.0) / 500.0);
            search_motion.set(0.0, -20.0 * (1.0 - s as f32), 1.0, s);
        });
        let anim = adw::TimedAnimation::new(&self.window, 0.0, 1.0, total as u32, target);
        anim.set_easing(adw::Easing::Linear);
        let anim_c = anim.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms as u64), move || {
            anim_c.play();
        });
    }
}

/// Is `v` on the output whose workspaces `ws` describes? (Unknown: yes.)
fn on_output(v: &wayfire::View, ws: &wayfire::Workspaces) -> bool {
    v.output_id.is_none_or(|o| o == ws.output_id)
}

/// Columns of the app grid / search results for `n` tiles (at most 8).
fn columns(n: usize) -> u32 {
    (n as u32).clamp(1, 8)
}

/// The dash's content, to skip rebuilds that would change nothing.
#[derive(Debug, PartialEq)]
struct DashKey {
    /// (app, its running windows) for the favorites and the others
    favorites: Vec<(String, Vec<u64>)>,
    others: Vec<(String, Vec<u64>)>,
    icon_size: i32,
}

fn app_key(app: &gio::AppInfo) -> String {
    app.id().map(|s| s.to_string()).unwrap_or_else(|| app.name().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::*;

    /// The overview as an ordinary window, without Wayfire: folders and
    /// their menus in it.
    ///
    ///     tests/gui.sh
    /// Apps the Store installs or has offloaded.
    #[test]
    #[ignore = "needs a display"]
    fn arriving_in_the_overview() {
        let home = std::env::temp_dir().join(format!("splash-arriving-ov-{}", std::process::id()));
        std::fs::create_dir_all(home.join("applications")).unwrap();
        std::fs::create_dir_all(home.join("run")).unwrap();
        std::env::set_var("XDG_DATA_HOME", &home);
        std::env::set_var("XDG_DATA_DIRS", home.join("none"));
        std::env::set_var("XDG_CONFIG_HOME", home.join("config"));
        std::env::set_var("XDG_RUNTIME_DIR", home.join("run"));
        std::env::remove_var("WAYFIRE_SOCKET");
        // a Store that writes down what it is asked
        let asked = home.join("asked");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        let store = home.join("bin/splash-store");
        let works = format!("#!/bin/sh\necho \"$@\" >> {}\n", asked.display());
        std::fs::write(&store, &works).unwrap();
        std::fs::set_permissions(&store, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::env::set_var("PATH", format!("{}:{}", home.join("bin").display(), std::env::var("PATH").unwrap()));
        crate::arriving::add_folders();
        let put = |dir: &str, id: &str, more: &str| {
            let text = format!("[Desktop Entry]\nType=Application\nName={}\nExec=true\nIcon=com.splashos.Files\n{more}\n", id.rsplit('.').next().unwrap());
            std::fs::write(home.join(dir).join(format!("{id}.desktop")), text).unwrap();
        };
        let (coming, away) = ("run/splash-store/installing/applications", "splash-store/offloaded/applications");
        put("applications", "org.x.Mail", "X-Flatpak=org.x.Mail");
        put(away, "org.x.Chess", "X-SplashOS-App=org.x.Chess\nX-SplashOS-State=offloaded");
        // back again: the real one goes first
        put(away, "org.x.Mail", "X-SplashOS-App=org.x.Mail\nX-SplashOS-State=offloaded");

        gtk::init().unwrap();
        window(&gtk::Label::new(None)).destroy();
        let app = adw::Application::new(Some("org.splashos.Test"), gio::ApplicationFlags::NON_UNIQUE);
        app.register(gio::Cancellable::NONE).unwrap();
        let monitor = gdk::Display::default().unwrap().monitors().item(0).and_downcast::<gdk::Monitor>().unwrap();
        let ov = Overview::new(&app, &monitor);
        ov.window.set_default_size(1280, 800);
        ov.window.set_decorated(false);
        ov.open_page(Page::Apps);
        settle(500);
        hands(&["manage".into()]);
        let tile = |name: &str| with_text::<gtk::Button>(&ov.window, name).unwrap_or_else(|| panic!("no {name}"));
        let bar = |name: &str| every::<gtk::ProgressBar>(&tile(name)).first().map(|b| b.fraction());
        let grey = |name: &str| every::<gtk::Image>(&tile(name)).iter().any(|i| i.has_css_class("arriving"));
        let last = || std::fs::read_to_string(&asked).unwrap_or_default().lines().last().map(String::from).unwrap_or_default();
        let pick = |name: &str, action: &str| {
            click(&tile(name), 3);
            until("a menu", || ov.app_menu.borrow().as_ref().is_some_and(|m| m.is_visible()));
            let menu = ov.app_menu.borrow().clone().unwrap();
            shot(ov.window.upcast_ref(), &format!("arriving-menu-{name}"));
            menu.popdown();
            menu.activate_action(action, None).unwrap();
            settle(300);
        };
        assert_eq!((bar("Chess"), grey("Chess"), bar("Mail"), grey("Mail")), (None, false, None, false));

        // one that is being installed comes while the grid is open
        put(coming, "org.x.Paint", "X-SplashOS-App=org.x.Paint\nX-SplashOS-State=installing");
        until("its icon", || with_text::<gtk::Button>(&ov.window, "Paint").is_some());
        assert_eq!((bar("Paint"), grey("Paint")), (Some(0.0), true));
        crate::arriving::pretend("org.x.Paint", 0.6);
        assert_eq!(bar("Paint"), Some(0.6));
        shot(ov.window.upcast_ref(), "arriving");
        pick("Paint", "app.stop");
        assert_eq!(last(), "--stop=org.x.Paint");

        // offloaded: a press downloads it, and the overview stays
        click(&tile("Chess"), 1);
        until("asked", || last() == "--restore=org.x.Chess");
        assert!(ov.open.get());
        crate::arriving::pretend("org.x.Chess", -1.0);
        assert_eq!((bar("Chess"), grey("Chess")), (Some(0.0), true));
        crate::arriving::pretend("org.x.Chess", 2.0);
        assert_eq!((bar("Chess"), grey("Chess")), (None, false));

        // it is there: the real one, in the same place
        put("applications", "org.x.Paint", "X-Flatpak=org.x.Paint");
        crate::arriving::pretend("org.x.Paint", 2.0);
        std::fs::remove_file(home.join(coming).join("org.x.Paint.desktop")).unwrap();
        until("the app itself", || with_text::<gtk::Button>(&ov.window, "Paint").is_some() && !grey("Paint"));
        pick("Mail", "app.offload");
        until("asked", || last() == "--offload=org.x.Mail");
        assert!(ov.open.get());

        // what the shell has to say about it
        const XML: &str = r#"<node><interface name="org.freedesktop.Notifications">
            <method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method>
            </interface></node>"#;
        let said: Rc<RefCell<Vec<String>>> = Rc::default();
        let bus = app.dbus_connection().unwrap();
        let s = said.clone();
        bus.register_object("/org/freedesktop/Notifications", &gio::DBusNodeInfo::for_xml(XML).unwrap().lookup_interface("org.freedesktop.Notifications").unwrap())
            .method_call(move |_, _, _, _, _, args, call| {
                s.borrow_mut().push(args.child_value(3).str().unwrap().into());
                call.return_value(Some(&(1u32,).to_variant()));
            })
            .build()
            .unwrap();
        let _ = gio::bus_own_name_on_connection(&bus, "org.freedesktop.Notifications", gio::BusNameOwnerFlags::NONE, |_, _| (), |_, _| ());
        settle(200);
        // all that went well was not worth a word: an older Store does not
        // know these options, and without one there is nothing to ask
        std::fs::write(&store, "#!/bin/sh\necho \"Unknown option $1\" >&2\nexit 1\n").unwrap();
        pick("Mail", "app.offload");
        until("said", || said.borrow().last().is_some_and(|t| t == "Mail Was Not Offloaded"));
        click(&tile("Chess"), 1);
        until("said", || said.borrow().last().is_some_and(|t| t == "Chess Was Not Downloaded"));
        std::fs::remove_file(&store).unwrap();
        let path = std::env::var("PATH").unwrap();
        std::env::set_var("PATH", home.join("bin"));
        crate::arriving::ask("offload", "org.x.Mail", "Mail");
        until("said", || said.borrow().len() == 3);
        std::env::set_var("PATH", path);

        // that one asks in a window: the overview makes way
        std::fs::write(&store, works).unwrap();
        std::fs::set_permissions(&store, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        pick("Mail", "app.uninstall");
        until("asked", || last() == "--uninstall=org.x.Mail");
        assert!(!ov.open.get());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    #[ignore = "needs a display"]
    fn folders_in_the_overview() {
        let home = std::env::temp_dir().join(format!("splash-overview-{}", std::process::id()));
        std::fs::create_dir_all(home.join("applications")).unwrap();
        for name in ["Chess", "Go", "Mail"] {
            let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=true\nIcon=application-x-executable\nCategories=Game;\n");
            std::fs::write(home.join(format!("applications/org.x.{name}.desktop")), text).unwrap();
        }
        std::env::set_var("XDG_DATA_HOME", &home);
        std::env::set_var("XDG_DATA_DIRS", home.join("none"));
        std::env::set_var("XDG_CONFIG_HOME", home.join("config"));
        std::env::remove_var("WAYFIRE_SOCKET");
        gtk::init().unwrap();
        // its style
        window(&gtk::Label::new(None)).destroy();
        let app = adw::Application::new(Some("org.splashos.Test"), gio::ApplicationFlags::NON_UNIQUE);
        app.register(gio::Cancellable::NONE).unwrap();
        let monitor = gdk::Display::default().unwrap().monitors().item(0).and_downcast::<gdk::Monitor>().unwrap();
        let ov = Overview::new(&app, &monitor);
        ov.window.set_default_size(1280, 800);
        ov.window.set_decorated(false);
        ov.open_page(Page::Apps);
        settle(500);
        hands(&["manage".into()]);
        let tile = |name: &str| with_text::<gtk::Button>(&ov.window, name);
        let menu = || ov.app_menu.borrow().clone();
        let pick = |tile: &gtk::Button, action: &str| {
            click(tile, 3);
            until("a menu", || menu().is_some_and(|m| m.is_visible()));
            let menu = menu().unwrap();
            menu.popdown();
            menu.activate_action(action, None).unwrap();
            settle(300);
        };

        // an app in a new folder, from its menu; the name is typed at once
        pick(&tile("Mail").unwrap(), "app.new-folder");
        assert!(tile("Mail").is_some() && tile("Games").is_some());
        assert!(!ov.search.has_focus() && ov.search.delegate().is_some_and(|d| !d.has_focus()));
        // Escape: the name stays, then the folder closes, then the page
        key("Escape");
        key("Escape");
        assert!(tile("Mail").is_none() && ov.page.get() == Page::Apps);
        until("typing searches", || ov.search.delegate().is_some_and(|d| d.has_focus()));
        // the menu of the folder
        pick(&tile("Games").unwrap(), "app.open");
        shot(ov.window.upcast_ref(), "overview-folder");
        // Search finds what is in one
        ov.search.set_text("mail");
        until("the results", || ov.page.get() == Page::Search && tile("Mail").is_some());
        until("only those", || tile("Chess").is_none());
        key("Escape");
        assert!(ov.page.get() == Page::Windows);
        ov.toggle_apps();
        settle(400);
        assert!(tile("Mail").is_none() && tile("Games").is_some());
        // closed with a folder open: the next time it is closed
        click(&tile("Games").unwrap(), 1);
        assert!(tile("Mail").is_some());
        ov.close(true);
        ov.open_page(Page::Apps);
        settle(400);
        assert!(tile("Mail").is_none());
        // back to the grid
        pick(&tile("Games").unwrap(), "app.dissolve");
        assert!(tile("Mail").is_some() && tile("Games").is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Files in the search, with a splash-search that answers what the test
    /// wants: small pictures, Enter, and what is said when there is nothing.
    #[test]
    #[ignore = "needs a display"]
    fn files_in_the_overview() {
        let home = std::env::temp_dir().join(format!("splash-found-{}", std::process::id()));
        for d in ["applications", "bin", "config"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        // what kinds of files there are: without the folders of the system
        // nobody knows a PNG
        std::os::unix::fs::symlink("/usr/share/mime", home.join("mime")).unwrap();
        let app_file = |id: &str, more: &str| std::fs::write(home.join(format!("applications/{id}.desktop")), format!("[Desktop Entry]\nType=Application\nIcon=application-x-executable\n{more}\n")).unwrap();
        app_file("org.x.Vault", "Name=Vault\nExec=true\nKeywords=authentication;\nComment=An application for locks");
        // what opens files writes down which
        let opened = home.join("opened");
        let opener = home.join("bin/opener");
        std::fs::write(&opener, format!("#!/bin/sh\necho \"$1\" >> {}\n", opened.display())).unwrap();
        app_file("org.x.Opener", &format!("Name=Opener\nExec={} %f\nMimeType=image/png;text/plain;\nNoDisplay=true", opener.display()));
        std::fs::write(home.join("config/mimeapps.list"), "[Default Applications]\nimage/png=org.x.Opener.desktop\ntext/plain=org.x.Opener.desktop\n").unwrap();
        // The real program forgets small pictures at a new question, and so
        // does this one: it makes none before the second question.
        let search = home.join("bin/splash-search");
        std::fs::write(
            &search,
            format!(
                r#"#!/usr/bin/env python3
import json, os, sys, time
home = "{}"
def say(v): print(json.dumps(v), flush=True)
def one(name, kind, why): return {{"path": f"{{home}}/{{name}}", "kind": kind, "why": why, "at": None, "text": ""}}
cats = [one(f"IMG_{{i}}.png", "picture", "seen") for i in range(8)]
for line in sys.stdin:
    v = json.loads(line)
    open(home + "/asked", "a").write(line)
    if "small" in v:
        if last != "cat": say({{"small": v["small"], "at": v["at"], "is": v["small"]}})
        continue
    last = q = v["q"]
    if q == "gone": sys.exit()
    found = cats if q in ("cat", "cats", "slow", "caat") else [one("notes.txt", "document", "name")] if q == "notes" else []
    say({{"n": v["n"], "found": [f for f in found if f["why"] != "seen"], "last": False}})
    if q in ("slow", "nothing"): time.sleep(0.6)
    say({{"n": v["n"], "found": found, "last": True, "scanning": q in ("early", "cats"), "meant": "cat" if q == "caat" else None}})
"#,
                home.display()
            ),
        )
        .unwrap();
        for f in [&opener, &search] {
            std::fs::set_permissions(f, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        let dot = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 40, 30).unwrap();
        dot.fill(0xe0803000);
        for i in 0..8 {
            dot.savev(home.join(format!("IMG_{i}.png")), "png", &[]).unwrap();
        }
        std::fs::write(home.join("notes.txt"), "notes").unwrap();
        std::env::set_var("SPLASH_SEARCH", &search);
        std::env::set_var("XDG_DATA_HOME", &home);
        std::env::set_var("XDG_DATA_DIRS", home.join("none"));
        std::env::set_var("XDG_CONFIG_HOME", home.join("config"));
        std::env::remove_var("WAYFIRE_SOCKET");
        gtk::init().unwrap();
        window(&gtk::Label::new(None)).destroy();
        let app = adw::Application::new(Some("org.splashos.Test"), gio::ApplicationFlags::NON_UNIQUE);
        app.register(gio::Cancellable::NONE).unwrap();
        let monitor = gdk::Display::default().unwrap().monitors().item(0).and_downcast::<gdk::Monitor>().unwrap();
        let ov = Overview::new(&app, &monitor);
        ov.window.set_default_size(1280, 800);
        ov.window.set_decorated(false);
        ov.open_page(Page::Apps);
        settle(500);
        hands(&["manage".into()]);
        let there = |text: &str| every::<gtk::Label>(&ov.window).iter().any(|l| l.text().starts_with(text));
        let tiles = || every::<gtk::Button>(&ov.window).into_iter().filter(|b| b.has_css_class("found-tile")).count();
        let small = || every::<gtk::Picture>(&ov.window).into_iter().filter(|p| p.has_css_class("there")).count();
        let last = || std::fs::read_to_string(&opened).unwrap_or_default().lines().last().map(String::from).unwrap_or_default();
        let count = || std::fs::read_to_string(&opened).unwrap_or_default().lines().count();

        // pictures, and not the app with "authentication" and "application"
        ov.search.set_text("cat");
        until("the pictures", || tiles() == 8);
        // (the app grid fades out)
        until("only the pictures", || there("Pictures and Videos") && !there("Vault"));
        assert!(!there("Still looking"));
        assert_eq!(small(), 0);
        // the same are found by the next letter: the small ones come after all
        ov.search.set_text("cats");
        until("the small pictures", || small() == 8);
        until("that there may be more", || there("Still looking"));
        assert!(!there("No Results"));
        shot(ov.window.upcast_ref(), "found-pictures");

        // mistyped: said what it is for, until something else is typed
        assert!(!there("Including results"));
        ov.search.set_text("caat");
        until("what was meant", || there("Including results for “cat”") && tiles() == 8);
        shot(ov.window.upcast_ref(), "found-meant");
        ov.search.set_text("cats");
        until("as it was typed", || !there("Including results") && tiles() == 8);

        // nothing: said when it is sure, not before
        ov.search.set_text("nothing");
        settle(350);
        assert!(!there("No Results"), "too early");
        until("nothing", || there("No Results") && tiles() == 0);
        assert!(!there("Still looking"));
        shot(ov.window.upcast_ref(), "found-nothing");
        ov.search.set_text("early");
        until("not yet", || there("No Results") && there("Still looking"));
        shot(ov.window.upcast_ref(), "found-early");
        // an app is a result
        ov.search.set_text("vault");
        until("the app", || there("Vault") && !there("No Results"));
        settle(400);
        assert!(!there("No Results"));
        // the program ended: another one answers
        ov.search.set_text("gone");
        settle(400);
        ov.search.set_text("cats");
        until("a new one", || tiles() == 8);

        // Enter right after the last letter opens what those letters find,
        // not what is still shown
        ov.search.set_text("notes");
        ov.search.emit_activate();
        assert_eq!(count(), 0);
        until("the file", || last().ends_with("/notes.txt"));
        assert!(!ov.open.get());
        // with the answer there: at once
        ov.open_page(Page::Apps);
        ov.search.set_text("cat");
        until("the pictures", || tiles() == 8);
        ov.search.emit_activate();
        until("the picture", || last().ends_with("/IMG_0.png"));
        // another letter, and closing: Enter is forgotten
        ov.open_page(Page::Apps);
        ov.search.set_text("slow");
        ov.search.emit_activate();
        settle(200);
        ov.search.set_text("cats");
        until("the pictures", || tiles() == 8);
        ov.search.set_text("slow");
        ov.search.emit_activate();
        settle(200);
        ov.close(true);
        settle(900);
        assert_eq!(count(), 2);
        std::fs::remove_dir_all(home).unwrap();
    }
}
