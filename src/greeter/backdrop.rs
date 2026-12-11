//! The login screen's wallpaper widget: the image of the day full screen
//! ("cover"), crossfading to a new image when one lands while the login
//! screen is up, with a zoom for the intro and the login animation.

use crate::wallpaper::cover;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Backdrop {
        /// (previous, current) - crossfaded by `mix`
        pub textures: RefCell<(Option<gdk::Texture>, Option<gdk::Texture>)>,
        pub mix: Cell<f64>,
        pub zoom: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Backdrop {
        const NAME: &'static str = "SplashGreeterBackdrop";
        type Type = super::Backdrop;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Backdrop {
        fn constructed(&self) {
            self.parent_constructed();
            self.zoom.set(1.0);
            self.mix.set(1.0);
            self.obj().add_css_class("wallpaper");
        }
    }

    impl WidgetImpl for Backdrop {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (w, h) = (widget.width() as f32, widget.height() as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let screen = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.push_clip(&screen);
            let textures = self.textures.borrow();
            let mix = self.mix.get();
            for (texture, alpha) in [(&textures.0, 1.0 - mix), (&textures.1, mix)] {
                let Some(texture) = texture else { continue };
                if alpha <= 0.0 {
                    continue;
                }
                let dest = cover(texture.width() as f32, texture.height() as f32, screen, self.zoom.get() as f32);
                snapshot.push_opacity(alpha);
                snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Trilinear, &dest);
                snapshot.pop();
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Backdrop(ObjectSubclass<imp::Backdrop>)
        @extends gtk::Widget;
}

impl Default for Backdrop {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Backdrop {
    /// Show `texture`; the previous image (if any) is kept for a crossfade
    /// driven with `set_mix` from 0 to 1.
    pub fn set_texture(&self, texture: gdk::Texture) {
        let imp = self.imp();
        let mut t = imp.textures.borrow_mut();
        t.0 = t.1.replace(texture);
        imp.mix.set(if t.0.is_some() { 0.0 } else { 1.0 });
        drop(t);
        self.queue_draw();
    }

    pub fn set_mix(&self, mix: f64) {
        self.imp().mix.set(mix);
        if mix >= 1.0 {
            self.imp().textures.borrow_mut().0 = None;
        }
        self.queue_draw();
    }

    pub fn set_zoom(&self, zoom: f64) {
        self.imp().zoom.set(zoom);
        self.queue_draw();
    }
}
