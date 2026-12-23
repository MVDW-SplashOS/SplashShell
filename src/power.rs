//! Sleep after a while without anybody there, and what the power button does
//! (Settings › Power; the keys are in data/com.splashos.power.gschema.xml).
//! The screen going off is Wayfire's work (input.rs hands it the time).
//!
//! Wayfire says when nobody is there (ext-idle-notify): it knows all input,
//! and what keeps the computer awake, such as a film.

use crate::logind;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{self as notification, ExtIdleNotificationV1};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

const SCHEMA: &str = "com.splashos.power";

/// Which way of asking this is: an answer to an older one means nothing.
#[derive(Default)]
struct Idle {
    now: u32,
    fired: bool,
}

impl Dispatch<ExtIdleNotificationV1, u32> for Idle {
    fn event(s: &mut Self, _: &ExtIdleNotificationV1, e: notification::Event, of: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(e, notification::Event::Idled) && *of == s.now {
            s.fired = true;
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Idle {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(Idle: ignore WlSeat);
delegate_noop!(Idle: ExtIdleNotifierV1);

/// Tells when nobody has been there for a time.
struct Watcher {
    connection: Connection,
    queue: RefCell<EventQueue<Idle>>,
    state: RefCell<Idle>,
    notifier: ExtIdleNotifierV1,
    seat: WlSeat,
    asked: RefCell<Option<ExtIdleNotificationV1>>,
}

impl Watcher {
    fn new(idle: impl Fn() + 'static) -> Result<Rc<Watcher>, String> {
        let connection = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, queue) = registry_queue_init::<Idle>(&connection).map_err(|e| e.to_string())?;
        let q = queue.handle();
        let notifier = globals.bind(&q, 1..=1, ()).map_err(|e| e.to_string())?;
        let seat = globals.bind(&q, 1..=1, ()).map_err(|e| e.to_string())?;
        let w = Rc::new(Watcher { connection, queue: RefCell::new(queue), state: RefCell::default(), notifier, seat, asked: RefCell::default() });
        let fd = w.connection.as_fd().as_raw_fd();
        let me = w.clone();
        glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| match me.read() {
            Ok(fired) => {
                if fired {
                    idle();
                }
                glib::ControlFlow::Continue
            }
            Err(e) => {
                eprintln!("splash-shell: no longer told when nobody is there: {e}");
                glib::ControlFlow::Break
            }
        });
        Ok(w)
    }

    fn read(&self) -> Result<bool, String> {
        let mut queue = self.queue.borrow_mut();
        if let Some(guard) = queue.prepare_read() {
            match guard.read() {
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                r => {
                    r.map_err(|e| e.to_string())?;
                }
            }
        }
        let mut state = self.state.borrow_mut();
        queue.dispatch_pending(&mut state).map_err(|e| e.to_string())?;
        Ok(std::mem::take(&mut state.fired))
    }

    /// Counts from now; 0: do not tell.
    fn ask(&self, seconds: u32) {
        if let Some(old) = self.asked.take() {
            old.destroy();
        }
        let mut state = self.state.borrow_mut();
        state.now += 1;
        state.fired = false;
        if seconds > 0 {
            let n = self.notifier.get_idle_notification(seconds.saturating_mul(1000), &self.seat, &self.queue.borrow().handle(), state.now);
            self.asked.replace(Some(n));
        }
        let _ = self.connection.flush();
    }
}

pub struct Sleeper {
    settings: gio::Settings,
    /// keeps logind away from the power button
    button: RefCell<Option<OwnedFd>>,
    /// the latest question for one: an answer can come after a change
    turn: Cell<u32>,
}

impl Sleeper {
    /// None: without the settings (an older image).
    pub fn new() -> Option<Rc<Sleeper>> {
        let schema = gio::SettingsSchemaSource::default()?.lookup(SCHEMA, true)?;
        let settings = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
        let s = Rc::new(Sleeper { settings: settings.clone(), button: RefCell::default(), turn: Cell::default() });
        s.take_button();
        let weak = Rc::downgrade(&s);
        settings.connect_changed(Some("power-button"), move |_, _| {
            if let Some(s) = weak.upgrade() {
                s.take_button();
            }
        });
        match Watcher::new(|| logind::power("Suspend")) {
            Ok(w) => s.follow(w),
            Err(e) => eprintln!("splash-shell: no sleep after a while: {e}"),
        }
        Some(s)
    }

    /// Asks for the time that counts now: plugged in, or on battery.
    fn follow(&self, watcher: Rc<Watcher>) {
        let settings = self.settings.clone();
        let ask = Rc::new(move |on_battery: bool| watcher.ask(settings.uint(if on_battery { "sleep-on-battery" } else { "sleep-plugged-in" })));
        let battery = Rc::new(Cell::new(false));
        ask(false);
        let (a, b) = (ask.clone(), battery.clone());
        self.settings.connect_changed(None, move |_, key| {
            if key.starts_with("sleep-") {
                a(b.get());
            }
        });
        gio::DBusProxy::for_bus(gio::BusType::System, gio::DBusProxyFlags::NONE, None, "org.freedesktop.UPower", "/org/freedesktop/UPower", "org.freedesktop.UPower", gio::Cancellable::NONE, move |p| {
            let Ok(p) = p else { return };
            let look = move |p: &gio::DBusProxy| {
                let now = p.cached_property("OnBattery").and_then(|v| v.get::<bool>()).unwrap_or(false);
                if battery.replace(now) != now {
                    ask(now);
                }
            };
            look(&p);
            let kept = p.clone();
            p.connect_local("g-properties-changed", false, move |_| {
                look(&kept);
                None
            });
        });
    }

    fn take_button(self: &Rc<Self>) {
        self.turn.set(self.turn.get() + 1);
        self.button.take();
        if self.settings.string("power-button") == "power-off" {
            return;
        }
        let (weak, turn) = (Rc::downgrade(self), self.turn.get());
        gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |bus| {
            let Ok(bus) = bus else { return eprintln!("splash-shell: the power button: no system bus") };
            let args = ("handle-power-key", "SplashOS", "Settings says what the power button does", "block").to_variant();
            bus.call_with_unix_fd_list(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
                "Inhibit",
                Some(&args),
                None,
                gio::DBusCallFlags::NONE,
                -1,
                None::<&gio::UnixFDList>,
                gio::Cancellable::NONE,
                move |r| match r {
                    Ok((_, fds)) => {
                        // (steal: it is ours, to close)
                        let fd = fds.and_then(|f| f.steal_fds().into_iter().next()).map(|f| unsafe { OwnedFd::from_raw_fd(f) });
                        if let Some(s) = weak.upgrade().filter(|s| s.turn.get() == turn) {
                            s.button.replace(fd);
                        }
                    }
                    Err(e) => eprintln!("splash-shell: the power button: {e}"),
                },
            );
        });
    }

    /// The button (Wayfire's [command] binding). Without the lock logind does
    /// what it does.
    pub fn button(&self) {
        if self.button.borrow().is_some() && self.settings.string("power-button") == "suspend" {
            logind::power("Suspend");
        }
    }
}
