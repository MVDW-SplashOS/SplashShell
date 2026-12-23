//! The desktop background: the same image of the day the login screen
//! shows (crate::wallpaper), on a layer-shell background surface per
//! monitor. The image is decoded once, off the main thread, and shared.
//!
//! It also makes the frosted backdrop of the overview - the wallpaper
//! blurred (wallpaper::blurred), GNOME with "Blur my Shell" - for the
//! splash-overview plugin and the app grid. Without the plugin it draws the
//! overview itself: as it opens, the wallpaper shrinks into a rounded
//! workspace card on the blurred backdrop, with the neighbouring workspaces
//! peeking in from the sides; Wayfire's scale plugin arranges the windows
//! inside that card.

use crate::layout::{self, Rect};
use crate::wallpaper;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The overview backdrop: a neutral #141416. Also in style.css
/// (.overview-backdrop.dimmed) and the splash-overview plugin's
/// `background` option (plugin/splash-overview.xml, data/wayfire.ini).
const OVERVIEW_BG: gdk::RGBA = gdk::RGBA::new(0.078, 0.078, 0.086, 1.0);

/// The tint over the blurred wallpaper (navy, so white text and the glass
/// dash read on bright images too). The plugin gets the same.
pub const BACKDROP_TINT: [f64; 4] = [0.078, 0.078, 0.086, 0.30];
const BACKDROP_TINT_RGBA: gdk::RGBA = gdk::RGBA::new(0.078, 0.078, 0.086, 0.30);

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Wallpaper {
        pub texture: RefCell<Option<gdk::Texture>>,
        pub blurred: RefCell<Option<gdk::Texture>>,
        pub zoom: Cell<f64>,
        /// 0 = desktop, 1 = overview
        pub overview: Cell<f64>,
        pub peek_left: Cell<bool>,
        pub peek_right: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Wallpaper {
        const NAME: &'static str = "SplashShellWallpaper";
        type Type = super::Wallpaper;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Wallpaper {
        fn constructed(&self) {
            self.parent_constructed();
            self.zoom.set(1.0);
            self.obj().add_css_class("wallpaper");
        }
    }

    impl Wallpaper {
        /// The wallpaper, "cover"-scaled into `r` with rounded corners.
        fn card(&self, snapshot: &gtk::Snapshot, texture: &gdk::Texture, r: Rect, radius: f32, alpha: f32) {
            let bounds = graphene::Rect::new(r.x, r.y, r.w, r.h);
            let dest = wallpaper::cover(texture.width() as f32, texture.height() as f32, bounds, self.zoom.get() as f32);
            let corner = graphene::Size::new(radius, radius);
            snapshot.push_opacity(alpha as f64);
            snapshot.push_rounded_clip(&gsk::RoundedRect::new(bounds, corner, corner, corner, corner));
            snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Trilinear, &dest);
            snapshot.pop();
            snapshot.pop();
        }
    }

    impl WidgetImpl for Wallpaper {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (w, h) = (widget.width(), widget.height());
            if w <= 0 || h <= 0 {
                return;
            }
            let p = self.overview.get() as f32;
            let full = Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
            let screen = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);

            if p > 0.0 {
                snapshot.append_color(&OVERVIEW_BG, &screen);
                if let Some(blurred) = self.blurred.borrow().as_ref() {
                    let dest = wallpaper::cover(blurred.width() as f32, blurred.height() as f32, screen, 1.0);
                    snapshot.push_clip(&screen);
                    snapshot.append_scaled_texture(blurred, gsk::ScalingFilter::Linear, &dest);
                    snapshot.pop();
                    snapshot.append_color(&BACKDROP_TINT_RGBA, &screen);
                }
            }
            let Some(texture) = self.texture.borrow().clone() else { return };
            let target = layout::card(w, h, false);
            let card = Rect::lerp(full, target, p);
            let radius = layout::card_radius(w, target) * p;
            for (side, shown) in [(-1.0, self.peek_left.get()), (1.0, self.peek_right.get())] {
                if shown && p > 0.0 {
                    let n = layout::neighbour(w, card, side);
                    // neighbours are dimmer, like GNOME's inactive workspaces
                    self.card(snapshot, &texture, n, radius, p * 0.75);
                }
            }
            self.card(snapshot, &texture, card, radius, 1.0);
        }
    }
}

glib::wrapper! {
    pub struct Wallpaper(ObjectSubclass<imp::Wallpaper>) @extends gtk::Widget;
}

impl Wallpaper {
    pub fn new() -> Self {
        let w: Self = glib::Object::new();
        w.set_hexpand(true);
        w.set_vexpand(true);
        w
    }

    pub fn set_texture(&self, texture: Option<gdk::Texture>) {
        *self.imp().texture.borrow_mut() = texture;
        self.queue_draw();
    }

    pub fn set_blurred(&self, texture: Option<gdk::Texture>) {
        *self.imp().blurred.borrow_mut() = texture;
        self.queue_draw();
    }

    pub fn set_zoom(&self, zoom: f64) {
        self.imp().zoom.set(zoom);
        self.queue_draw();
    }

    /// Overview progress, 0 (desktop) .. 1 (overview).
    pub fn set_overview(&self, p: f64) {
        self.imp().overview.set(p);
        self.queue_draw();
    }

    pub fn set_peeks(&self, left: bool, right: bool) {
        self.imp().peek_left.set(left);
        self.imp().peek_right.set(right);
        self.queue_draw();
    }
}

/// The background surfaces, one per monitor (`sync` follows hotplug), all
/// showing the same image of the day: decoded once, replaced live when a
/// new one lands.
pub struct Backgrounds {
    app: adw::Application,
    texture: RefCell<Option<gdk::Texture>>,
    blurred: RefCell<Option<gdk::Texture>>,
    surfaces: RefCell<Vec<(gdk::Monitor, gtk::ApplicationWindow, Wallpaper)>>,
    watch: RefCell<Option<gio::FileMonitor>>,
    on_blurred: RefCell<Vec<Box<dyn Fn(&gdk::Texture)>>>,
}

impl Backgrounds {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        Rc::new(Backgrounds {
            app: app.clone(),
            texture: RefCell::default(),
            blurred: RefCell::default(),
            surfaces: RefCell::default(),
            watch: RefCell::default(),
            on_blurred: RefCell::default(),
        })
    }

    /// One surface per monitor in `monitors`: new monitors get one (with
    /// `opacity`), gone ones lose theirs.
    pub fn sync(&self, monitors: &[gdk::Monitor], opacity: f64) {
        let mut surfaces = self.surfaces.borrow_mut();
        surfaces.retain(|(monitor, window, _)| {
            let keep = monitors.contains(monitor);
            if !keep {
                window.destroy();
            }
            keep
        });
        for monitor in monitors {
            if surfaces.iter().any(|(m, _, _)| m == monitor) {
                continue;
            }
            let (window, wall) = surface(&self.app, monitor);
            wall.set_texture(self.texture.borrow().clone());
            wall.set_blurred(self.blurred.borrow().clone());
            window.set_opacity(opacity);
            window.present();
            surfaces.push((monitor.clone(), window, wall));
        }
    }

    pub fn surfaces(&self) -> Vec<(gtk::ApplicationWindow, Wallpaper)> {
        self.surfaces.borrow().iter().map(|(_, w, wall)| (w.clone(), wall.clone())).collect()
    }

    pub fn wall_for(&self, monitor: &gdk::Monitor) -> Option<Wallpaper> {
        self.surfaces.borrow().iter().find(|(m, _, _)| m == monitor).map(|(_, _, wall)| wall.clone())
    }

    /// What is laid over the wallpaper of `monitor`.
    pub fn over(&self, monitor: &gdk::Monitor) -> Option<gtk::Overlay> {
        self.surfaces.borrow().iter().find(|(m, _, _)| m == monitor).and_then(|(_, window, _)| window.child()).and_downcast()
    }

    /// Call `f` with the blurred wallpaper whenever there is a new one
    /// (and right away if there is one already).
    pub fn connect_blurred(&self, f: impl Fn(&gdk::Texture) + 'static) {
        if let Some(t) = self.blurred.borrow().as_ref() {
            f(t);
        }
        self.on_blurred.borrow_mut().push(Box::new(f));
    }

    fn show(self: &Rc<Self>, texture: Option<gdk::Texture>) {
        for (_, _, wall) in self.surfaces.borrow().iter() {
            wall.set_texture(texture.clone());
        }
        *self.texture.borrow_mut() = texture.clone();
        // the frosted backdrop, off the main thread
        let Some(texture) = texture else { return };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(blurred) = wallpaper::blurred(texture).await else { return };
            let Some(this) = weak.upgrade() else { return };
            for (_, _, wall) in this.surfaces.borrow().iter() {
                wall.set_blurred(Some(blurred.clone()));
            }
            *this.blurred.borrow_mut() = Some(blurred.clone());
            for f in this.on_blurred.borrow().iter() {
                f(&blurred);
            }
        });
    }

    /// Load the image of the day (`ready` runs after this first attempt)
    /// and keep watching for new ones.
    pub fn load(self: &Rc<Self>, ready: impl FnOnce() + 'static) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            this.show(wallpaper::load().await);
            ready();
        });
        let weak = Rc::downgrade(self);
        let again = move || {
            let weak = weak.clone();
            glib::spawn_future_local(async move {
                // a broken new image keeps the old one up
                let Some(texture) = wallpaper::load().await else { return };
                if let Some(this) = weak.upgrade() {
                    this.show(Some(texture));
                }
            });
        };
        if let Some(chosen) = wallpaper::background() {
            let again = again.clone();
            chosen.connect_changed(Some("picture-uri"), move |_, _| again());
            // for as long as the shell runs
            std::mem::forget(chosen);
        }
        *self.watch.borrow_mut() = wallpaper::watch(again);
    }
}

/// One background surface for `monitor`.
fn surface(app: &adw::Application, monitor: &gdk::Monitor) -> (gtk::ApplicationWindow, Wallpaper) {
    let window = gtk::ApplicationWindow::new(app);
    window.add_css_class("background-window");
    window.init_layer_shell();
    window.set_namespace(Some("splash-background"));
    window.set_layer(Layer::Background);
    window.set_monitor(Some(monitor));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_exclusive_zone(-1);
    let wall = Wallpaper::new();
    // the widgets lie over it
    window.set_child(Some(&gtk::Overlay::builder().child(&wall).build()));
    (window, wall)
}
