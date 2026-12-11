//! systemd-logind calls shared by the shell (log out, restart, power off)
//! and the login screen (sleep, restart, shut down). Asynchronous; a
//! refusal (polkit, an inhibitor) is logged as "logind <Method>: <error>".

use gtk::prelude::*;
use gtk::{gio, glib};

/// org.freedesktop.login1.Manager.<method>(args).
pub fn manager(method: &'static str, args: glib::Variant) {
    call("/org/freedesktop/login1", "org.freedesktop.login1.Manager", method, args);
}

/// The power actions: Suspend / Reboot / PowerOff, not interactive.
pub fn power(method: &'static str) {
    manager(method, (false,).to_variant());
}

/// End the current session (back to the login screen).
pub fn terminate_session() {
    match std::env::var("XDG_SESSION_ID") {
        Ok(id) => manager("TerminateSession", (id,).to_variant()),
        Err(_) => eprintln!("splash-shell: XDG_SESSION_ID not set, cannot log out"),
    }
}

/// org.freedesktop.login1.Session.SetBrightness on this session: the
/// backlight without root.
pub fn set_brightness(device: &str, raw: u32) {
    call(
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
        "SetBrightness",
        ("backlight", device, raw).to_variant(),
    );
}

fn call(path: &'static str, interface: &'static str, method: &'static str, args: glib::Variant) {
    gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |bus| {
        let bus = match bus {
            Ok(bus) => bus,
            Err(e) => {
                eprintln!("splash-shell: logind {method}: no system bus: {e}");
                return;
            }
        };
        bus.call(
            Some("org.freedesktop.login1"),
            path,
            interface,
            method,
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            move |r| {
                if let Err(e) = r {
                    eprintln!("splash-shell: logind {method}: {e}");
                }
            },
        );
    });
}
