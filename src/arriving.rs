//! Apps that have an icon but are not here: the Store is installing them, or
//! they were offloaded to save space. It keeps desktop files for them in two
//! folders, and tells over the bus how far one is (SplashStore, place.rs).

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

const STORE: &str = "com.splashos.Store";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    /// not here, a press downloads it
    Offloaded,
    /// 0 to 1
    Installing(f64),
}

type Watcher = (glib::WeakRef<gtk::Widget>, String, Box<dyn Fn()>);

thread_local! {
    /// what the Store works on now
    static PARTS: RefCell<HashMap<String, f64>> = RefCell::default();
    static WATCHERS: RefCell<Vec<Watcher>> = RefCell::default();
}

fn installing() -> PathBuf {
    glib::user_runtime_dir().join("splash-store/installing")
}

/// Adds the Store's folders as the last ones with apps, so that an app that
/// is really there goes first. Before GLib looks, and before any thread.
pub fn add_folders() {
    let full = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let data = full("XDG_DATA_HOME").or_else(|| Some(full("HOME")?.join(".local/share")));
    let ours = [full("XDG_RUNTIME_DIR").map(|d| d.join("splash-store/installing")), data.map(|d| d.join("splash-store/offloaded"))];
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&full("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into())).collect();
    for d in ours.into_iter().flatten() {
        // there from the start: changes in it are seen
        let _ = std::fs::create_dir_all(d.join("applications"));
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    if let Ok(all) = std::env::join_paths(dirs) {
        std::env::set_var("XDG_DATA_DIRS", all);
    }
}

/// Hears from the Store for as long as the shell runs.
pub fn listen(bus: &gio::DBusConnection) {
    #[allow(deprecated)]
    bus.signal_subscribe(Some(STORE), Some("com.splashos.Store.Installing"), Some("Progress"), Some("/com/splashos/Store"), None, gio::DBusSignalFlags::NONE, |_, _, _, _, _, v| {
        if let Some((id, part)) = v.get::<(String, f64)>() {
            progress(&id, part);
        }
    });
    // it stopped halfway: what it was doing is not done any more
    gio::bus_watch_name_on_connection(bus, STORE, gio::BusNameWatcherFlags::NONE, |_, _, _| (), |_, _| gone());
}

fn gone() {
    let _ = std::fs::remove_dir_all(installing().join("icons"));
    for f in std::fs::read_dir(installing().join("applications")).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(f.path());
    }
    let ids: Vec<String> = PARTS.with_borrow_mut(|p| p.drain().map(|(id, _)| id).collect());
    ids.iter().for_each(|id| tell(id));
}

/// Below 0 it waits, above 1 it is over.
fn progress(id: &str, part: f64) {
    PARTS.with_borrow_mut(|p| if part > 1.0 { p.remove(id) } else { p.insert(id.into(), part.max(0.0)) });
    tell(id);
}

fn tell(id: &str) {
    // one may make icons that watch too
    let all = WATCHERS.take();
    for (w, of, f) in &all {
        if of == id && w.upgrade().is_some() {
            f();
        }
    }
    WATCHERS.with_borrow_mut(|now| now.extend(all.into_iter().filter(|w| w.0.upgrade().is_some())));
}

/// The app this icon stands for, when it is not here itself.
pub fn stands_for(app: &gio::AppInfo) -> Option<(String, State)> {
    let app = app.downcast_ref::<gio::DesktopAppInfo>()?;
    let id = app.string("X-SplashOS-App")?.to_string();
    let part = PARTS.with_borrow(|p| p.get(&id).copied());
    let state = match (part, app.string("X-SplashOS-State")?.as_str()) {
        (Some(p), _) => State::Installing(p),
        (None, "installing") => State::Installing(0.0),
        (None, "offloaded") => State::Offloaded,
        _ => return None,
    };
    Some((id, state))
}

/// An installed app of flatpak's, which the Store can take away.
pub fn from_store(app: &gio::AppInfo) -> Option<String> {
    app.downcast_ref::<gio::DesktopAppInfo>()?.string("X-Flatpak").map(String::from).filter(|id| !id.is_empty())
}

/// Asks the Store to do something with an app, and says so when it does not:
/// it has no window of its own then to say it in.
pub fn ask(what: &str, id: &str, name: &str) {
    let arg = if what == "show" { format!("appstream:{id}") } else { format!("--{what}={id}") };
    let store = match gio::Subprocess::newv(&["splash-store".as_ref(), arg.as_ref()], gio::SubprocessFlags::NONE) {
        Ok(s) => s,
        Err(e) => return refused(what, name, e.message()),
    };
    let (what, name) = (what.to_string(), name.to_string());
    store.clone().wait_async(gio::Cancellable::NONE, move |r| {
        // one that was stopped from outside had a reason
        if r.is_ok() && store.has_exited() && store.exit_status() != 0 {
            refused(&what, &name, "The Store that is running may be an older one. Close it, or restart the computer, and try again.");
        }
    });
}

fn refused(what: &str, name: &str, why: &str) {
    eprintln!("splash-shell: the Store did not {what} {name}: {why}");
    let title = match what {
        "offload" => format!("{name} Was Not Offloaded"),
        "restore" => format!("{name} Was Not Downloaded"),
        "stop" => format!("{name} Was Not Stopped"),
        "uninstall" => format!("{name} Was Not Uninstalled"),
        _ => "The Store Did Not Open".into(),
    };
    let n = gio::Notification::new(&title);
    n.set_body(Some(why));
    if let Some(app) = gio::Application::default() {
        app.send_notification(Some("store-refused"), &n);
    }
}

/// Its icon: grey with a bar while it is installed, with an arrow when it is
/// offloaded. None for an app that is here.
pub fn icon(app: &gio::AppInfo, size: i32) -> Option<gtk::Widget> {
    let (id, _) = stands_for(app)?;
    let image = gtk::Image::builder().pixel_size(size).build();
    if let Some(icon) = app.icon() {
        image.set_from_gicon(&icon);
    }
    let bar = gtk::ProgressBar::builder().halign(gtk::Align::Center).valign(gtk::Align::End).width_request(size * 3 / 4).margin_bottom(size / 12).can_target(false).css_classes(["arriving-bar"]).build();
    let arrow = gtk::Image::builder().icon_name("folder-download-symbolic").pixel_size((size / 6).max(10)).halign(gtk::Align::End).valign(gtk::Align::End).can_target(false).css_classes(["offloaded-sign"]).build();
    let all = gtk::Overlay::builder().child(&image).halign(gtk::Align::Center).build();
    all.add_overlay(&bar);
    all.add_overlay(&arrow);
    let (app, weak) = (app.clone(), all.downgrade());
    let show = move || {
        let (Some((_, state)), Some(_)) = (stands_for(&app), weak.upgrade()) else { return };
        let part = match state {
            State::Installing(p) => Some(p),
            State::Offloaded => None,
        };
        bar.set_visible(part.is_some());
        bar.set_fraction(part.unwrap_or(0.0));
        arrow.set_visible(part.is_none());
        if part.is_some() { image.add_css_class("arriving") } else { image.remove_css_class("arriving") }
    };
    show();
    let w = all.upcast::<gtk::Widget>();
    WATCHERS.with_borrow_mut(|l| {
        l.retain(|w| w.0.upgrade().is_some());
        l.push((w.downgrade(), id, Box::new(show)));
    });
    Some(w)
}

#[cfg(test)]
pub fn pretend(id: &str, part: f64) {
    progress(id, part);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_last() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old: Vec<_> = ["XDG_DATA_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_DIRS"].map(|k| (k, std::env::var_os(k))).into();
        let dir = std::env::temp_dir().join(format!("splash-arriving-{}", std::process::id()));
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        std::env::set_var("XDG_RUNTIME_DIR", dir.join("run"));
        std::env::set_var("XDG_DATA_DIRS", "/a:/b");
        add_folders();
        add_folders();
        let d = dir.display();
        assert_eq!(std::env::var("XDG_DATA_DIRS").unwrap(), format!("/a:/b:{d}/run/splash-store/installing:{d}/data/splash-store/offloaded"));
        assert!(dir.join("data/splash-store/offloaded/applications").is_dir());
        for (k, v) in old {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
