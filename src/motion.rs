//! A wrapper that moves, scales and fades its child at draw time, without
//! touching the layout - used for the login fly-in and other animations -
//! and the easing curves the animations share.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene};
use std::cell::Cell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Motion {
        pub dx: Cell<f32>,
        pub dy: Cell<f32>,
        pub scale: Cell<f32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Motion {
        const NAME: &'static str = "SplashMotion";
        type Type = super::Motion;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Motion {
        fn constructed(&self) {
            self.parent_constructed();
            self.scale.set(1.0);
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Motion {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let Some(child) = widget.first_child() else { return };
            let (w, h) = (widget.width() as f32, widget.height() as f32);
            let s = self.scale.get();
            snapshot.save();
            snapshot.translate(&graphene::Point::new(w / 2.0 + self.dx.get(), h / 2.0 + self.dy.get()));
            snapshot.scale(s, s);
            snapshot.translate(&graphene::Point::new(-w / 2.0, -h / 2.0));
            widget.snapshot_child(&child, snapshot);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct Motion(ObjectSubclass<imp::Motion>) @extends gtk::Widget;
}

impl Motion {
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let m: Self = glib::Object::new();
        child.set_parent(&m);
        m
    }

    /// Offset (px), scale and opacity applied when drawing.
    pub fn set(&self, dx: f32, dy: f32, scale: f32, opacity: f64) {
        self.imp().dx.set(dx);
        self.imp().dy.set(dy);
        self.imp().scale.set(scale);
        self.set_opacity(opacity);
        self.queue_draw();
    }
}

// ---- easing ------------------------------------------------------------------
// Shared by the shell and the login screen. All clamp t to 0..1.

pub fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Overshoots slightly, then settles - the dash icons "land".
pub fn ease_out_back(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.4;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

pub fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Progress of a sub-animation that runs from `start` to `end` (0..1) of a
/// whole timeline at `v`, eased.
pub fn phase(v: f64, start: f64, end: f64) -> f64 {
    smoothstep((v - start) / (end - start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing() {
        for f in [ease_out_cubic, ease_out_back, smoothstep] {
            assert_eq!(f(-1.0), 0.0);
            assert!((f(2.0) - 1.0).abs() < 1e-12);
        }
        assert!(ease_out_back(0.8) > 1.0, "overshoots");
        assert!((smoothstep(0.5) - 0.5).abs() < 1e-12);
        assert_eq!(phase(0.1, 0.2, 0.6), 0.0);
        assert!((phase(0.4, 0.2, 0.6) - 0.5).abs() < 1e-12);
        assert_eq!(phase(0.9, 0.2, 0.6), 1.0);
    }
}
