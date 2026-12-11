//! Coverage builds for the e2e tests (`--features coverage`, compiled with
//! `-C instrument-coverage`; see tests/e2e/coverage.sh).
//!
//! The greeter and the session shell are started by greetd, which passes
//! no environment through, so LLVM_PROFILE_FILE cannot be used: the profile
//! path is set here instead. Every process writes
//! /run/splash-coverage/<boot id>-<pid>.profraw (the e2e harness mounts a
//! host directory there), unique across the reboots the tests trigger.
//!
//! The profile is written by an atexit handler, which a signal would skip:
//! SIGTERM / SIGHUP / SIGINT (logout, greetd stopping, shutdown) exit
//! cleanly instead. GTK leaves with _exit() when the compositor goes away
//! (logout: Wayfire may exit first), so the profile is also written every
//! two seconds.

use gtk::glib;
use std::ffi::{c_char, CString};

extern "C" {
    fn __llvm_profile_set_filename(name: *const c_char);
    fn __llvm_profile_write_file() -> i32;
}

const DIR: &str = "/run/splash-coverage";

pub fn init() {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().replace('-', ""))
        .unwrap_or_else(|_| "noboot".into());
    let path = CString::new(format!("{DIR}/{boot}-%p.profraw")).unwrap();
    // the runtime keeps the pointer: leak it
    unsafe { __llvm_profile_set_filename(path.into_raw()) };

    for signal in [libc_signal::SIGTERM, libc_signal::SIGHUP, libc_signal::SIGINT] {
        glib::unix_signal_add_local(signal, || std::process::exit(0));
    }
    glib::timeout_add_seconds_local(2, || {
        unsafe { __llvm_profile_write_file() };
        glib::ControlFlow::Continue
    });
}

/// Signal numbers (Linux), without a libc dependency.
mod libc_signal {
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
}
