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
//! one empty one.

use crate::apps;
use crate::layout;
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

pub struct Overview {
    pub window: gtk::ApplicationWindow,
    backdrop: gtk::Box,
    search: gtk::SearchEntry,
    search_motion: Motion,
    stack: gtk::Stack,
    dash: gtk::Box,
    dash_motion: Motion,
    dash_items: RefCell<Vec<Motion>>,
    peek_left: gtk::Button,
    peek_right: gtk::Button,
    results: gtk::FlowBox,
    /// the app grid is filled (again) when it is next shown
    grid_stale: Cell<bool>,
    grid: gtk::FlowBox,
    /// keeps telling us about installed / removed apps
    _app_monitor: gio::AppInfoMonitor,
    /// an input region update waits for the frame's layout
    layout_queued: Cell<bool>,
    open: Cell<bool>,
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
            .width_request(380)
            .halign(gtk::Align::Center)
            .build();
        search.add_css_class("pill");
        let search_motion = Motion::new(&search);
        search_motion.set_halign(gtk::Align::Center);
        search_motion.set_valign(gtk::Align::Start);
        search_motion.set_margin_top(layout::SEARCH_TOP);

        // ---- pages ------------------------------------------------------
        let windows_page = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(1)
            .max_children_per_line(8)
            .row_spacing(24)
            .column_spacing(24)
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Center)
            .build();
        grid.add_css_class("app-grid");
        let grid_scroll = gtk::ScrolledWindow::builder()
            .child(&grid)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let results = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .max_children_per_line(8)
            .row_spacing(24)
            .column_spacing(24)
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Center)
            .build();
        results.add_css_class("app-grid");
        let results_scroll = gtk::ScrolledWindow::builder()
            .child(&results)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(200)
            .vexpand(true)
            .margin_top(layout::SEARCH_TOP + layout::SEARCH_HEIGHT + 24)
            .margin_bottom(layout::DASH_BOTTOM + layout::DASH_HEIGHT + 24)
            .build();
        stack.add_named(&windows_page, Some("windows"));
        stack.add_named(&grid_scroll, Some("apps"));
        stack.add_named(&results_scroll, Some("search"));

        // ---- dash --------------------------------------------------------
        let dash = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        dash.add_css_class("dash");
        let dash_motion = Motion::new(&dash);
        dash_motion.set_halign(gtk::Align::Center);
        dash_motion.set_valign(gtk::Align::End);
        dash_motion.set_margin_bottom(layout::DASH_BOTTOM);

        // ---- neighbour workspace cards (click to switch) -----------------
        let peek_left = gtk::Button::new();
        let peek_right = gtk::Button::new();
        for (b, align) in [(&peek_left, gtk::Align::Start), (&peek_right, gtk::Align::End)] {
            b.add_css_class("peek");
            b.set_halign(align);
            b.set_valign(gtk::Align::Start);
            b.set_visible(false);
        }

        // backdrop (app grid / search) under the content
        let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
        backdrop.add_css_class("overview-backdrop");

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
            search: search.clone(),
            search_motion,
            stack,
            dash,
            dash_motion,
            dash_items: RefCell::default(),
            peek_left: peek_left.clone(),
            peek_right: peek_right.clone(),
            results,
            grid_stale: Cell::new(true),
            grid,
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
        });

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
                }
            });
        }
        {
            let this = this.clone();
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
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
                    this.rebuild_dash();
                }
            });
        }

        this.refresh_views();
        this.refresh_workspaces();
        this.rebuild_dash();
        this
    }

    /// Does the splash-overview plugin draw the workspace cards?
    pub fn uses_plugin(&self) -> bool {
        self.plugin
    }

    /// Move to `monitor` (the primary changed); an open overview closes.
    pub fn set_monitor(self: &Rc<Self>, monitor: &gdk::Monitor) {
        self.close(true);
        self.window.set_monitor(Some(monitor));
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

    pub fn toggle_apps(self: &Rc<Self>) {
        if self.open.get() && self.page.get() == Page::Apps {
            self.close(true);
        } else {
            self.open_page(Page::Apps);
        }
    }

    pub fn open_page(self: &Rc<Self>, page: Page) {
        if !self.open.get() {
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
    }

    /// Hide the overview; `end_scale` also ends scale if it is running.
    pub fn close(&self, end_scale: bool) {
        if !self.open.get() {
            return;
        }
        self.open.set(false);
        self.window.set_visible(false);
        if end_scale && self.scale_active.get() {
            self.scale_active.set(false);
            if self.plugin {
                wayfire::overview::close();
            } else {
                wayfire::toggle_scale();
            }
        }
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
        let Some(clock) = self.window.frame_clock() else { return };
        if self.layout_queued.replace(true) {
            return;
        }
        let this = self.clone();
        let handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
        let h = handler.clone();
        handler.set(Some(clock.connect_after_paint(move |clock| {
            if let Some(id) = h.take() {
                clock.disconnect(id);
            }
            this.layout_queued.set(false);
            this.update_layout();
        })));
        clock.request_phase(gdk::FrameClockPhase::AFTER_PAINT);
    }

    fn update_layout(&self) {
        let (w, h) = (self.window.width(), self.window.height());
        if w <= 0 || h <= 0 {
            return;
        }
        let card = layout::card(w, h);
        let view = self.ws_view.get();
        let windows = self.page.get() == Page::Windows;

        // neighbour cards: the visible slice beside the current card
        let left_w = (card.x - layout::CARD_GAP).max(0.0) as i32;
        let right_x = (card.x + card.w + layout::CARD_GAP) as i32;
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
        while let Some(c) = self.dash.first_child() {
            self.dash.remove(&c);
        }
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

        let mut items = Vec::new();
        let mut add = |this: &Rc<Self>, app: &gio::AppInfo| {
            let running: Vec<u64> = views
                .iter()
                .filter(|v| apps::matches(app, &v.app_id))
                .map(|v| v.id)
                .collect();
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

        let show_apps = gtk::Button::from_icon_name("view-app-grid-symbolic");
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

    fn dash_item(self: &Rc<Self>, app: &gio::AppInfo, running: Vec<u64>) -> Motion {
        let image = gtk::Image::builder().pixel_size(52).build();
        if let Some(icon) = app.icon() {
            image.set_from_gicon(&icon);
        }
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

        let this = self.clone();
        let app = app.clone();
        button.connect_clicked(move |_| {
            if let Some(id) = running.first() {
                this.close(true);
                wayfire::focus_view(*id);
            } else {
                this.launch(&app);
            }
        });
        Motion::new(&overlay)
    }

    // ---- app grid and search ------------------------------------------------

    fn app_tile(self: &Rc<Self>, app: &gio::AppInfo) -> gtk::Button {
        let image = gtk::Image::builder().pixel_size(96).build();
        if let Some(icon) = app.icon() {
            image.set_from_gicon(&icon);
        }
        let label = gtk::Label::builder()
            .label(app.display_name())
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(14)
            .justify(gtk::Justification::Center)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&image);
        content.append(&label);
        let button = gtk::Button::builder().child(&content).build();
        button.add_css_class("app-tile");
        let this = self.clone();
        let app = app.clone();
        button.connect_clicked(move |_| this.launch(&app));
        button
    }

    fn build_grid(self: &Rc<Self>) {
        if !self.grid_stale.replace(false) {
            return;
        }
        while let Some(c) = self.grid.first_child() {
            self.grid.remove(&c);
        }
        let apps = apps::all();
        // a FlowBox is as wide as its maximum columns: with fewer apps than
        // that, cap the columns so the tiles stay centered
        self.grid.set_max_children_per_line(columns(apps.len()));
        for app in &apps {
            self.grid.append(&self.app_tile(app));
        }
    }

    fn show_results(self: &Rc<Self>, query: &str) {
        while let Some(c) = self.results.first_child() {
            self.results.remove(&c);
        }
        let found: Vec<gio::AppInfo> = apps::search(query).into_iter().take(24).collect();
        self.results.set_max_children_per_line(columns(found.len()));
        for app in &found {
            self.results.append(&self.app_tile(app));
        }
        if self.page.get() != Page::Search {
            self.set_page(Page::Search);
        }
    }

    fn launch(self: &Rc<Self>, app: &gio::AppInfo) {
        self.close(true);
        apps::launch(app);
    }

    // ---- login intro --------------------------------------------------------

    /// The first overview after login: the dash icons fly in from below the
    /// screen one after another, the search field fades in.
    pub fn intro(self: &Rc<Self>, delay_ms: u32) {
        self.open_page(Page::Windows);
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
