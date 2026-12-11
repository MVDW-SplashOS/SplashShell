//! Bindings for the widgets SplashAdwaita (the SplashOS libadwaita fork)
//! adds on top of upstream libadwaita 1.6, which the libadwaita crate does
//! not know: AdwFeatureToggle (a quick settings tile) and
//! AdwWorkspaceIndicator (the Activities button's dots). Their look comes
//! from the library's stylesheet, like every other Adw widget.

use gtk::glib;
use gtk::glib::prelude::*;

mod ffi {
    use gtk::glib::ffi::GType;
    use std::ffi::{c_char, c_void, CStr};

    #[repr(C)]
    pub struct AdwFeatureToggle {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct AdwWorkspaceIndicator {
        _private: [u8; 0],
    }

    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    /// `<symbol>()` of the loaded libadwaita, looked up at run time: an
    /// upstream libadwaita (CI builds, other distros) still links, and
    /// says clearly what is missing.
    fn get_type(symbol: &CStr) -> GType {
        // libadwaita must be loaded (and linked: --as-needed drops it from
        // a binary that uses no other adw_* symbol)
        let _ = <adw::Bin as gtk::glib::prelude::StaticType>::static_type();
        // RTLD_DEFAULT is NULL on glibc
        let f = unsafe { dlsym(std::ptr::null_mut(), symbol.as_ptr()) };
        assert!(!f.is_null(), "{symbol:?} missing: splash-shell needs SplashAdwaita (the SplashOS libadwaita)");
        let f: extern "C" fn() -> GType = unsafe { std::mem::transmute(f) };
        f()
    }

    pub fn adw_feature_toggle_get_type() -> GType {
        get_type(c"adw_feature_toggle_get_type")
    }

    pub fn adw_workspace_indicator_get_type() -> GType {
        get_type(c"adw_workspace_indicator_get_type")
    }
}

glib::wrapper! {
    /// A quick settings tile: icon, title, subtitle, on/off, optional arrow.
    pub struct FeatureToggle(Object<ffi::AdwFeatureToggle>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;

    match fn {
        type_ => || ffi::adw_feature_toggle_get_type(),
    }
}

impl FeatureToggle {
    pub fn new(title: &str, has_menu: bool) -> Self {
        glib::Object::builder()
            .property("title", title)
            .property("has-menu", has_menu)
            .build()
    }

    pub fn set_icon_name(&self, icon: &str) {
        self.set_property("icon-name", icon);
    }

    pub fn set_subtitle(&self, subtitle: &str) {
        self.set_property("subtitle", subtitle);
    }

    pub fn is_active(&self) -> bool {
        self.property("active")
    }

    /// From code: does not emit `toggled`.
    pub fn set_active(&self, active: bool) {
        self.set_property("active", active);
    }

    /// The user clicked the tile (`is_active` already has the new state).
    pub fn connect_toggled<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_closure("toggled", false, glib::closure_local!(move |t: &Self| f(t)))
    }

    /// The user clicked the arrow.
    pub fn connect_menu_activated<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_closure("menu-activated", false, glib::closure_local!(move |t: &Self| f(t)))
    }
}

glib::wrapper! {
    /// The workspaces as dots, the current one as a pill.
    pub struct WorkspaceIndicator(Object<ffi::AdwWorkspaceIndicator>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;

    match fn {
        type_ => || ffi::adw_workspace_indicator_get_type(),
    }
}

impl Default for WorkspaceIndicator {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl WorkspaceIndicator {
    pub fn set(&self, current: i64, count: i64) {
        let count = count.max(1) as u32;
        self.set_property("n-workspaces", count);
        self.set_property("current", current.clamp(0, i64::from(u32::MAX)) as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Needs a display and SplashAdwaita; skipped without them (the chroot
    /// coverage build has no display).
    #[test]
    fn widgets() {
        if gtk::init().is_err() {
            eprintln!("no display, skipping");
            return;
        }
        let t = FeatureToggle::new("Wi-Fi", true);
        assert_eq!(t.property::<String>("title"), "Wi-Fi");
        assert!(t.property::<bool>("has-menu"));
        t.set_icon_name("network-wireless-symbolic");
        t.set_subtitle("HomeNet");
        assert_eq!(t.property::<String>("subtitle"), "HomeNet");

        let toggled = Rc::new(Cell::new(0));
        let menu = Rc::new(Cell::new(0));
        let (a, b) = (toggled.clone(), menu.clone());
        t.connect_toggled(move |_| a.set(a.get() + 1));
        t.connect_menu_activated(move |_| b.set(b.get() + 1));
        // from code: no toggled
        t.set_active(true);
        assert!(t.is_active());
        assert_eq!(toggled.get(), 0);
        t.emit_by_name::<()>("toggled", &[]);
        t.emit_by_name::<()>("menu-activated", &[]);
        assert_eq!((toggled.get(), menu.get()), (1, 1));

        let w = WorkspaceIndicator::default();
        w.set(2, 4);
        assert_eq!(w.property::<u32>("n-workspaces"), 4);
        assert_eq!(w.property::<u32>("current"), 2);
        w.set(-3, 0);
        assert_eq!((w.property::<u32>("n-workspaces"), w.property::<u32>("current")), (1, 0));
    }
}
