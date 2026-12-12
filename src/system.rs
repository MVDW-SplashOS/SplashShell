//! System state for the quick settings and the media keys: audio volume
//! (PipeWire via wpctl/pactl), screen brightness (sysfs + logind
//! SetBrightness, no root needed), battery (UPower) and networking
//! (NetworkManager via nmcli). Everything runs asynchronously on the GLib
//! main loop; watchers re-read the state when the services report changes.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// processes
// ---------------------------------------------------------------------------

/// Run a command, hand its stdout (None on failure) to `done`.
pub fn run(args: &[&str], done: impl FnOnce(Option<String>) + 'static) {
    let argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let proc = gio::Subprocess::newv(
        &argv,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
    );
    let Ok(proc) = proc else {
        done(None);
        return;
    };
    let p = proc.clone();
    let cmd = args.join(" ");
    proc.communicate_utf8_async(None, gio::Cancellable::NONE, move |r| {
        let ok = p.is_successful();
        match r {
            Ok((out, err)) => {
                if !ok {
                    if let Some(e) = err.filter(|e| !e.is_empty()) {
                        eprintln!("splash-shell: {cmd}: {}", e.trim());
                    }
                }
                done(if ok { Some(out.map(|s| s.to_string()).unwrap_or_default()) } else { None })
            }
            Err(_) => done(None),
        }
    });
}

/// Run a command, report (success, stderr) - for actions whose error the
/// user should see (nmcli connect).
pub fn run_status(args: &[&str], done: impl FnOnce(bool, String) + 'static) {
    run_status_input(args, None, done);
}

/// `run_status` with `input` on the command's stdin (secrets: unlike the
/// command line, other users cannot read it from /proc).
pub fn run_status_input(args: &[&str], input: Option<String>, done: impl FnOnce(bool, String) + 'static) {
    let argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let mut flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
    if input.is_some() {
        flags |= gio::SubprocessFlags::STDIN_PIPE;
    }
    let Ok(proc) = gio::Subprocess::newv(&argv, flags) else {
        done(false, "could not start command".into());
        return;
    };
    let p = proc.clone();
    proc.communicate_utf8_async(input, gio::Cancellable::NONE, move |r| {
        let err = r.ok().and_then(|(_, e)| e).map(|s| s.trim().to_string()).unwrap_or_default();
        done(p.is_successful(), err)
    });
}

/// Run a long-lived command and call `line` for every stdout line; restart
/// it (after a pause) when it exits - the services may start later.
pub fn watch_lines(args: &'static [&'static str], line: impl Fn(&str) + 'static) {
    let line: Rc<dyn Fn(&str)> = Rc::new(line);
    spawn_watch(args, line);
}

fn spawn_watch(args: &'static [&'static str], line: Rc<dyn Fn(&str)>) {
    let argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let restart = {
        let line = line.clone();
        move || {
            let line = line.clone();
            glib::timeout_add_local_once(Duration::from_secs(5), move || spawn_watch(args, line));
        }
    };
    let Ok(proc) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE) else {
        restart();
        return;
    };
    let Some(out) = proc.stdout_pipe() else {
        restart();
        return;
    };
    let data = gio::DataInputStream::new(&out);
    read_next(data, line, Rc::new(restart), proc);
}

fn read_next(data: gio::DataInputStream, line: Rc<dyn Fn(&str)>, restart: Rc<dyn Fn()>, proc: gio::Subprocess) {
    let d = data.clone();
    data.read_line_utf8_async(glib::Priority::DEFAULT, gio::Cancellable::NONE, move |r| match r {
        Ok(Some(l)) => {
            line(l.as_str());
            read_next(d, line, restart, proc);
        }
        _ => {
            proc.force_exit();
            restart();
        }
    });
}

/// Coalesce bursts of change events into one refresh.
pub fn debounced(ms: u64, f: impl Fn() + 'static) -> impl Fn() {
    let pending = Rc::new(std::cell::Cell::new(false));
    let f = Rc::new(f);
    move || {
        if pending.replace(true) {
            return;
        }
        let pending = pending.clone();
        let f = f.clone();
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            pending.set(false);
            f();
        });
    }
}

// ---------------------------------------------------------------------------
// audio (PipeWire default sink)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    pub level: f64,
    pub muted: bool,
}

const SINK: &str = "@DEFAULT_AUDIO_SINK@";

pub const MICROPHONE: &str = "@DEFAULT_AUDIO_SOURCE@";

pub fn volume_get(done: impl FnOnce(Option<Volume>) + 'static) {
    level_get(SINK, done);
}

pub fn level_get(of: &str, done: impl FnOnce(Option<Volume>) + 'static) {
    // "Volume: 0.40" or "Volume: 0.40 [MUTED]"
    run(&["wpctl", "get-volume", of], move |out| done(out.as_deref().and_then(parse_volume)));
}

fn parse_volume(out: &str) -> Option<Volume> {
    let rest = out.trim().strip_prefix("Volume:")?.trim();
    let level = rest.split_whitespace().next()?.parse::<f64>().ok()?;
    Some(Volume { level, muted: rest.contains("[MUTED]") })
}

pub fn volume_set(level: f64) {
    level_set(SINK, level);
}

pub fn level_set(of: &str, level: f64) {
    let v = format!("{:.3}", level.clamp(0.0, 1.0));
    run(&["wpctl", "set-volume", "-l", "1.0", of, &v], |_| {});
    if level > 0.0 {
        run(&["wpctl", "set-mute", of, "0"], |_| {});
    }
}

pub fn volume_toggle_mute() {
    level_toggle_mute(SINK);
}

pub fn level_toggle_mute(of: &str) {
    run(&["wpctl", "set-mute", of, "toggle"], |_| {});
}

pub fn volume_icon(v: Option<Volume>) -> &'static str {
    match v {
        None => "audio-volume-muted-symbolic",
        Some(v) if v.muted || v.level <= 0.0 => "audio-volume-muted-symbolic",
        Some(v) if v.level < 0.34 => "audio-volume-low-symbolic",
        Some(v) if v.level < 0.67 => "audio-volume-medium-symbolic",
        Some(_) => "audio-volume-high-symbolic",
    }
}

pub fn microphone_icon(v: Option<Volume>) -> &'static str {
    match v {
        None => "microphone-sensitivity-muted-symbolic",
        Some(v) if v.muted || v.level <= 0.0 => "microphone-sensitivity-muted-symbolic",
        Some(v) if v.level < 0.34 => "microphone-sensitivity-low-symbolic",
        Some(v) if v.level < 0.67 => "microphone-sensitivity-medium-symbolic",
        Some(_) => "microphone-sensitivity-high-symbolic",
    }
}

/// Call `changed` whenever PipeWire reports a change of an output, a
/// microphone, what plays or the defaults; `records` when an app starts or
/// stops listening.
pub fn volume_watch(changed: impl Fn() + 'static, records: impl Fn() + 'static) {
    let (changed, records) = (debounced(120, changed), debounced(120, records));
    watch_lines(&["pactl", "subscribe"], move |l| {
        if l.contains("source-output") {
            records();
        } else if l.contains("sink") || l.contains("source") || l.contains("server") {
            changed();
        }
    });
}

// ---------------------------------------------------------------------------
// brightness (sysfs backlight, set through logind)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Backlight {
    pub name: String,
    dir: PathBuf,
    pub max: u32,
}

impl Backlight {
    /// The panel backlight, preferring firmware > platform > raw like GNOME.
    pub fn find() -> Option<Backlight> {
        Self::find_in(std::path::Path::new("/sys/class/backlight"))
    }

    fn find_in(class: &std::path::Path) -> Option<Backlight> {
        let mut best: Option<(u8, Backlight)> = None;
        for e in std::fs::read_dir(class).ok()?.flatten() {
            let dir = e.path();
            let rank = match std::fs::read_to_string(dir.join("type")).unwrap_or_default().trim() {
                "firmware" => 0,
                "platform" => 1,
                _ => 2,
            };
            // a device without a usable maximum is skipped, not fatal
            let max: u32 = std::fs::read_to_string(dir.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            if max == 0 {
                continue;
            }
            let b = Backlight { name: e.file_name().to_string_lossy().to_string(), dir, max };
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, b));
            }
        }
        best.map(|(_, b)| b)
    }

    pub fn get(&self) -> f64 {
        let cur: f64 = std::fs::read_to_string(self.dir.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0.0);
        cur / self.max as f64
    }

    /// Set 0..1 (never fully dark: the minimum is 1%).
    pub fn set(&self, level: f64) {
        let raw = ((level.clamp(0.01, 1.0) * self.max as f64).round() as u32).max(1);
        crate::logind::set_brightness(&self.name, raw);
    }
}

// ---------------------------------------------------------------------------
// battery (UPower display device)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Battery {
    pub present: bool,
    pub percent: f64,
    pub charging: bool,
    pub full: bool,
    pub icon: String,
}

pub struct Power {
    proxy: RefCell<Option<gio::DBusProxy>>,
}

impl Power {
    /// Connect to UPower; `changed` runs with the new state on every update.
    pub fn new(changed: impl Fn(Battery) + 'static) -> Rc<Power> {
        let power = Rc::new(Power { proxy: RefCell::new(None) });
        let p = power.clone();
        let changed = Rc::new(changed);
        gio::DBusProxy::for_bus(
            gio::BusType::System,
            gio::DBusProxyFlags::NONE,
            None,
            "org.freedesktop.UPower",
            "/org/freedesktop/UPower/devices/DisplayDevice",
            "org.freedesktop.UPower.Device",
            gio::Cancellable::NONE,
            move |r| {
                let Ok(proxy) = r else { return };
                let c = changed.clone();
                let pr = proxy.clone();
                proxy.connect_local("g-properties-changed", false, move |_| {
                    c(read_battery(&pr));
                    None
                });
                changed(read_battery(&proxy));
                *p.proxy.borrow_mut() = Some(proxy);
            },
        );
        power
    }
}

fn read_battery(p: &gio::DBusProxy) -> Battery {
    let get = |k: &str| p.cached_property(k);
    let ty = get("Type").and_then(|v| v.get::<u32>()).unwrap_or(0);
    let present = get("IsPresent").and_then(|v| v.get::<bool>()).unwrap_or(false) && ty == 2;
    let state = get("State").and_then(|v| v.get::<u32>()).unwrap_or(0);
    Battery {
        present,
        percent: get("Percentage").and_then(|v| v.get::<f64>()).unwrap_or(0.0),
        // 1 charging, 4 fully charged, 5 pending charge
        charging: state == 1 || state == 5,
        full: state == 4,
        icon: get("IconName")
            .and_then(|v| v.get::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "battery-missing-symbolic".into()),
    }
}

// ---------------------------------------------------------------------------
// networking (NetworkManager via nmcli)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct NetState {
    pub wifi_hw: bool,
    pub wifi_enabled: bool,
    /// SSID + signal of the active Wi-Fi connection
    pub wifi_active: Option<(String, u8)>,
    pub wired: bool,
    pub connecting: bool,
}

impl NetState {
    pub fn icon(&self) -> &'static str {
        if self.wired {
            "network-wired-symbolic"
        } else if let Some((_, s)) = &self.wifi_active {
            signal_icon(*s)
        } else if self.connecting {
            "network-wireless-acquiring-symbolic"
        } else if self.wifi_hw && !self.wifi_enabled {
            "network-wireless-disabled-symbolic"
        } else if self.wifi_hw {
            "network-wireless-offline-symbolic"
        } else {
            "network-wired-disconnected-symbolic"
        }
    }
}

pub fn signal_icon(s: u8) -> &'static str {
    match s {
        0..=19 => "network-wireless-signal-none-symbolic",
        20..=39 => "network-wireless-signal-weak-symbolic",
        40..=59 => "network-wireless-signal-ok-symbolic",
        60..=79 => "network-wireless-signal-good-symbolic",
        _ => "network-wireless-signal-excellent-symbolic",
    }
}

/// Split one `nmcli -t` line: fields separated by ':', '\:' and '\\' escaped.
pub fn nm_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        if esc {
            out.last_mut().unwrap().push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ':' {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out
}

pub fn net_get(done: impl FnOnce(NetState) + 'static) {
    run(&["nmcli", "-t", "-f", "TYPE,STATE", "device"], move |devs| {
        let mut st = NetState::default();
        for l in devs.unwrap_or_default().lines() {
            let f = nm_fields(l);
            let (ty, state) = (f.first().map(String::as_str), f.get(1).map(String::as_str).unwrap_or(""));
            match ty {
                Some("wifi") => {
                    st.wifi_hw = true;
                    if state.starts_with("connecting") {
                        st.connecting = true;
                    }
                }
                Some("ethernet") if state == "connected" => st.wired = true,
                _ => {}
            }
        }
        run(&["nmcli", "-t", "-f", "WIFI", "general"], move |w| {
            st.wifi_enabled = w.map(|w| w.trim() == "enabled").unwrap_or(false);
            if !(st.wifi_hw && st.wifi_enabled) {
                done(st);
                return;
            }
            run(&["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL", "device", "wifi", "list", "--rescan", "no"], move |l| {
                for line in l.unwrap_or_default().lines() {
                    let f = nm_fields(line);
                    if f.first().map(String::as_str) == Some("*") {
                        let sig = f.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
                        st.wifi_active = Some((f.get(1).cloned().unwrap_or_default(), sig));
                    }
                }
                done(st);
            });
        });
    });
}

#[derive(Clone, Debug)]
pub struct Network {
    pub ssid: String,
    pub signal: u8,
    pub secure: bool,
    pub active: bool,
    pub known: bool,
}

/// Visible Wi-Fi networks (strongest entry per SSID), active first.
pub fn wifi_list(rescan: bool, done: impl FnOnce(Vec<Network>) + 'static) {
    run(&["nmcli", "-t", "-f", "NAME,TYPE", "connection", "show"], move |conns| {
        let known: Vec<String> = conns
            .unwrap_or_default()
            .lines()
            .map(nm_fields)
            .filter(|f| f.get(1).map(String::as_str) == Some("802-11-wireless"))
            .filter_map(|f| f.into_iter().next())
            .collect();
        run(
            &["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "device", "wifi", "list", "--rescan", if rescan { "yes" } else { "auto" }],
            move |out| {
                let mut nets: Vec<Network> = Vec::new();
                for line in out.unwrap_or_default().lines() {
                    let f = nm_fields(line);
                    let ssid = f.get(1).cloned().unwrap_or_default();
                    if ssid.is_empty() {
                        continue;
                    }
                    let n = Network {
                        known: known.contains(&ssid),
                        active: f.first().map(String::as_str) == Some("*"),
                        signal: f.get(2).and_then(|s| s.parse().ok()).unwrap_or(0),
                        secure: f.get(3).is_some_and(|s| !s.is_empty() && s != "--"),
                        ssid,
                    };
                    match nets.iter_mut().find(|x| x.ssid == n.ssid) {
                        Some(x) => {
                            x.active |= n.active;
                            x.signal = x.signal.max(n.signal);
                        }
                        None => nets.push(n),
                    }
                }
                nets.sort_by(|a, b| b.active.cmp(&a.active).then(b.signal.cmp(&a.signal)));
                done(nets);
            },
        );
    });
}

pub fn wifi_set_enabled(on: bool) {
    run(&["nmcli", "radio", "wifi", if on { "on" } else { "off" }], |_| {});
}

/// Connect (known network or open: no password; new secured: password).
/// The password goes to nmcli's secret prompt (--ask) on stdin, never on
/// its command line, where every local user could read it. A wrong one
/// makes nmcli ask again, read end-of-file and fail.
pub fn wifi_connect(ssid: &str, password: Option<&str>, known: bool, done: impl FnOnce(bool, String) + 'static) {
    if known {
        run_status(&["nmcli", "connection", "up", "id", ssid], done);
    } else if let Some(pw) = password {
        run_status_input(&["nmcli", "--ask", "device", "wifi", "connect", ssid], Some(format!("{pw}\n")), done);
    } else {
        run_status(&["nmcli", "device", "wifi", "connect", ssid], done);
    }
}

pub fn wifi_disconnect(ssid: &str) {
    run(&["nmcli", "connection", "down", "id", ssid], |_| {});
}

/// Call `changed` whenever NetworkManager reports something.
pub fn net_watch(changed: impl Fn() + 'static) {
    let changed = debounced(300, changed);
    watch_lines(&["nmcli", "monitor"], move |_| changed());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Run the default main context until `done` or 10 s.
    fn spin(done: impl Fn() -> bool) {
        let ctx = glib::MainContext::default();
        let start = std::time::Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(10) {
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(done(), "timed out");
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splash-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn nmcli_terse_fields() {
        assert_eq!(nm_fields("*:My\\:Net:72"), ["*", "My:Net", "72"]);
        assert_eq!(nm_fields("a\\\\b:"), ["a\\b", ""]);
        assert_eq!(nm_fields(""), [""]);
    }

    #[test]
    fn icons() {
        assert_eq!(signal_icon(5), "network-wireless-signal-none-symbolic");
        assert_eq!(signal_icon(25), "network-wireless-signal-weak-symbolic");
        assert_eq!(signal_icon(45), "network-wireless-signal-ok-symbolic");
        assert_eq!(signal_icon(65), "network-wireless-signal-good-symbolic");
        assert_eq!(signal_icon(95), "network-wireless-signal-excellent-symbolic");

        let st = |f: fn(&mut NetState)| {
            let mut s = NetState::default();
            f(&mut s);
            s.icon()
        };
        assert_eq!(st(|s| s.wired = true), "network-wired-symbolic");
        assert_eq!(st(|s| s.wifi_active = Some(("x".into(), 70))), "network-wireless-signal-good-symbolic");
        assert_eq!(st(|s| s.connecting = true), "network-wireless-acquiring-symbolic");
        assert_eq!(st(|s| s.wifi_hw = true), "network-wireless-disabled-symbolic");
        assert_eq!(
            st(|s| {
                s.wifi_hw = true;
                s.wifi_enabled = true
            }),
            "network-wireless-offline-symbolic"
        );
        assert_eq!(st(|_| {}), "network-wired-disconnected-symbolic");

        let v = |level, muted| Some(Volume { level, muted });
        assert_eq!(volume_icon(None), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(v(0.5, true)), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(v(0.0, false)), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(v(0.2, false)), "audio-volume-low-symbolic");
        assert_eq!(volume_icon(v(0.5, false)), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon(v(0.9, false)), "audio-volume-high-symbolic");
    }

    #[test]
    fn wpctl_volume() {
        assert_eq!(parse_volume("Volume: 0.40\n"), Some(Volume { level: 0.4, muted: false }));
        assert_eq!(parse_volume("Volume: 0.40 [MUTED]"), Some(Volume { level: 0.4, muted: true }));
        assert_eq!(parse_volume("nonsense"), None);
        assert_eq!(parse_volume("Volume: loud"), None);
        assert_eq!(parse_volume("Volume:"), None);
    }

    #[test]
    fn backlight_preference() {
        let class = tmpdir("backlight");
        let dev = |name: &str, ty: Option<&str>, max: &str, cur: &str| {
            let d = class.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if let Some(ty) = ty {
                std::fs::write(d.join("type"), ty).unwrap();
            }
            std::fs::write(d.join("max_brightness"), max).unwrap();
            std::fs::write(d.join("brightness"), cur).unwrap();
        };
        assert!(Backlight::find_in(&class.join("missing")).is_none());
        dev("acpi_video0", Some("firmware\n"), "100", "25");
        dev("intel_backlight", Some("raw"), "19393", "100");
        dev("zero", Some("platform"), "0", "0");
        dev("plat", Some("platform"), "10", "5");
        dev("untyped", None, "10", "5");
        let b = Backlight::find_in(&class).unwrap();
        assert_eq!((b.name.as_str(), b.max), ("acpi_video0", 100));
        assert!((b.get() - 0.25).abs() < 1e-9);
        std::fs::write(class.join("acpi_video0/brightness"), "garbage").unwrap();
        assert_eq!(b.get(), 0.0);
        // a device with an unreadable maximum is skipped, the others stay
        std::fs::remove_file(class.join("plat/max_brightness")).unwrap();
        assert_eq!(Backlight::find_in(&class).unwrap().name, "acpi_video0");
        std::fs::remove_dir_all(&class).unwrap();
    }

    /// Everything on the GLib main loop in one test: the default context
    /// can only be owned by one thread, and tests run in parallel.
    #[test]
    fn main_loop() {
        let ctx = glib::MainContext::default();
        let _owner = ctx.acquire().expect("default main context");
        processes();
        watch_and_debounce();
    }

    fn processes() {
        // stdout of a successful command
        let out: Rc<RefCell<Option<Option<String>>>> = Rc::default();
        let o = out.clone();
        run(&["sh", "-c", "echo hello"], move |r| *o.borrow_mut() = Some(r));
        spin(|| out.borrow().is_some());
        assert_eq!(out.borrow().clone().unwrap().as_deref(), Some("hello\n"));

        // a failing command (with stderr) -> None
        let o = out.clone();
        *o.borrow_mut() = None;
        run(&["sh", "-c", "echo oops >&2; exit 3"], move |r| *o.borrow_mut() = Some(r));
        spin(|| out.borrow().is_some());
        assert_eq!(out.borrow().clone().unwrap(), None);

        // a failing command without stderr -> None
        let o = out.clone();
        *o.borrow_mut() = None;
        run(&["false"], move |r| *o.borrow_mut() = Some(r));
        spin(|| out.borrow().is_some());
        assert_eq!(out.borrow().clone().unwrap(), None);

        // a command that does not exist -> None, right away
        let o = out.clone();
        *o.borrow_mut() = None;
        run(&["/nonexistent/command"], move |r| *o.borrow_mut() = Some(r));
        assert_eq!(out.borrow().clone().unwrap(), None);

        // run_status: success flag + stderr
        let st: Rc<RefCell<Option<(bool, String)>>> = Rc::default();
        let s = st.clone();
        run_status(&["sh", "-c", "echo bad password >&2; exit 4"], move |ok, e| *s.borrow_mut() = Some((ok, e)));
        spin(|| st.borrow().is_some());
        assert_eq!(st.borrow().clone().unwrap(), (false, "bad password".to_string()));
        // input goes to stdin, not the command line
        let s = st.clone();
        *s.borrow_mut() = None;
        run_status_input(
            &["sh", "-c", "read pw; [ \"$pw\" = s3cret ] || { echo wrong >&2; exit 1; }"],
            Some("s3cret\n".into()),
            move |ok, e| *s.borrow_mut() = Some((ok, e)),
        );
        spin(|| st.borrow().is_some());
        assert_eq!(st.borrow().clone().unwrap(), (true, String::new()));
        let s = st.clone();
        *s.borrow_mut() = None;
        run_status(&["/nonexistent/command"], move |ok, e| *s.borrow_mut() = Some((ok, e)));
        assert_eq!(st.borrow().clone().unwrap(), (false, "could not start command".to_string()));
    }

    fn watch_and_debounce() {
        // every line, then a restart after the command exits
        let lines: Rc<RefCell<Vec<String>>> = Rc::default();
        let l = lines.clone();
        watch_lines(&["sh", "-c", "echo one; echo two"], move |s| l.borrow_mut().push(s.to_string()));
        spin(|| lines.borrow().len() >= 2);
        assert_eq!(lines.borrow()[..2], ["one".to_string(), "two".to_string()]);
        // a command that cannot start is retried later, not fatal
        watch_lines(&["/nonexistent/watch"], |_| {});

        let calls = Rc::new(Cell::new(0));
        let c = calls.clone();
        let f = debounced(20, move || c.set(c.get() + 1));
        f();
        f();
        f();
        spin(|| calls.get() == 1);
        std::thread::sleep(Duration::from_millis(60));
        glib::MainContext::default().iteration(false);
        assert_eq!(calls.get(), 1);
    }
}
