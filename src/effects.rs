//! Reduced Animations and Reduced Graphics (Settings › Appearance) in
//! Wayfire. GTK and SplashAdwaita follow the same two keys in the shell and
//! in apps; here the compositor's own animations stop, and its blur plugin
//! is unloaded: what it draws is most of the work without a graphics card.

use crate::wayfire;
use gtk::gio;
use gtk::prelude::*;
use serde_json::{json, Map, Value};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SCHEMA: &str = "com.splashos.desktop";
const REDUCED_GRAPHICS: &str = "reduced-graphics";

const PLUGINS: &str = "core/plugins";
/// Wayfire's options without animations.
const STILL: [(&str, &str); 9] = [
    ("animate/open_animation", "none"),
    ("animate/close_animation", "none"),
    ("animate/minimize_animation", "none"),
    ("scale/duration", "0ms"),
    ("vswitch/duration", "0ms"),
    ("vswipe/duration", "0ms"),
    ("switcher/speed", "0ms"),
    ("grid/type", "none"),
    ("splash-overview/duration", "0"),
];

/// The options for this choice; `own` has them as wayfire.ini set them.
fn options(own: &Map<String, Value>, still: bool, plain: bool) -> Map<String, Value> {
    let mut out = own.clone();
    if still {
        for (key, value) in STILL {
            out.entry(key).and_modify(|v| *v = value.into());
        }
    }
    if plain {
        if let Some(plugins) = own.get(PLUGINS).and_then(Value::as_str) {
            let left: Vec<&str> = plugins.split_whitespace().filter(|p| *p != "blur").collect();
            out.insert(PLUGINS.into(), left.join(" ").into());
        }
    }
    out
}

/// This Wayfire, and not one before it: its socket.
pub fn session() -> Option<String> {
    let m = std::fs::metadata(std::env::var("WAYFIRE_SOCKET").ok()?).ok()?;
    Some(format!("{}-{}.{}", m.ino(), m.ctime(), m.ctime_nsec()))
}

/// The options as wayfire.ini set them. They are asked once and kept for as
/// long as Wayfire runs: a shell that starts again would read its own.
pub fn own_options<'a>(file: &Path, session: &str, keys: impl IntoIterator<Item = &'a str>, ask: impl Fn(&str) -> Option<Value>) -> Map<String, Value> {
    let kept = std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if let Some(Value::Object(own)) = kept.filter(|k| k["session"] == session).map(|mut k| k["options"].take()) {
        return own;
    }
    let own: Map<String, Value> = keys.into_iter().filter_map(|key| Some((key.to_string(), ask(key)?))).collect();
    if let Err(e) = std::fs::write(file, json!({ "session": session, "options": own }).to_string()) {
        eprintln!("splash-shell: cannot write {}: {e}", file.display());
    }
    own
}

/// An option of the running Wayfire.
pub fn ask(key: &str) -> Option<Value> {
    let mut answer = wayfire::call("wayfire/get-config-option", json!({ "option": key }))?;
    Some(answer["value"].take()).filter(Value::is_string)
}

fn keys() -> impl Iterator<Item = &'static str> {
    STILL.iter().map(|(key, _)| *key).chain([PLUGINS])
}

fn kept_path() -> PathBuf {
    gtk::glib::user_runtime_dir().join("splash-shell-wayfire.json")
}

/// None: a SplashAdwaita without the key.
fn graphics() -> Option<gio::Settings> {
    let schema = gio::SettingsSchemaSource::default()?.lookup(SCHEMA, true)?;
    Some(gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

/// Applies both now, and when they change.
pub fn follow() {
    let (Some(session), Some(gtk)) = (session(), gtk::Settings::default()) else { return };
    let own = own_options(&kept_path(), &session, keys(), ask);
    let graphics = graphics();
    // empty: a shell that starts again always tells Wayfire once
    let last = std::cell::RefCell::new(Map::new());
    let (g, s) = (graphics.clone(), gtk.clone());
    let apply = std::rc::Rc::new(move || {
        let plain = g.as_ref().is_some_and(|g| g.boolean(REDUCED_GRAPHICS));
        let wanted = options(&own, !s.is_gtk_enable_animations(), plain);
        if last.replace(wanted.clone()) != wanted {
            wayfire::set_options(Value::Object(wanted));
        }
    });
    apply();
    let a = apply.clone();
    gtk.connect_gtk_enable_animations_notify(move |_| a());
    if let Some(g) = graphics {
        g.connect_changed(Some(REDUCED_GRAPHICS), move |_, _| apply());
        // it is followed for as long as the shell runs
        std::mem::forget(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_changes() {
        let own = json!({ PLUGINS: "animate \\\n blur  splash-overview", "animate/open_animation": "zoom", "scale/duration": "300ms circle" });
        let Value::Object(own) = own else { unreachable!() };
        assert_eq!(options(&own, false, false), own);
        let still = options(&own, true, false);
        assert_eq!((&still["animate/open_animation"], &still["scale/duration"], &still[PLUGINS]), (&json!("none"), &json!("0ms"), &own[PLUGINS]));
        assert_eq!(still.len(), own.len(), "only options this Wayfire has");
        let plain = options(&own, false, true);
        assert_eq!(plain[PLUGINS], "animate \\ splash-overview");
        assert_eq!(plain["animate/open_animation"], "zoom");
    }

    #[test]
    fn asked_once() {
        let file = std::env::temp_dir().join(format!("splash-effects-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let ask = |key: &str| (key == PLUGINS).then(|| json!("animate blur"));
        let first = own_options(&file, "1", keys(), ask);
        assert_eq!(Value::Object(first.clone()), json!({ PLUGINS: "animate blur" }));
        // the shell again: not what it set itself
        assert_eq!(own_options(&file, "1", keys(), |_| Some(json!("animate"))), first);
        // another Wayfire
        assert_eq!(own_options(&file, "2", keys(), |_| Some(json!("x")))[PLUGINS], "x");
        std::fs::write(&file, "oops").unwrap();
        assert_eq!(own_options(&file, "2", keys(), ask), first);
        std::fs::remove_file(file).unwrap();
    }
}
