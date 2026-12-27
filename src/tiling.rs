//! Tiling: windows share the screen instead of lying over each other. On and
//! off in Settings › Desktop (declared in
//! data/settings/com.splashos.Shell.json) and in the quick settings, which
//! write the same file. The splash-tiling plugin does the work.

use crate::desktopicons::settings_path;
use crate::system::debounced;
use crate::wayfire;
use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::path::Path;

const ON: &str = "window-tiling";
const GAP: &str = "window-gap";
const MOST: f64 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Choice {
    on: bool,
    gap: i64,
}

pub fn values(file: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

impl Choice {
    fn read(file: &Path) -> Choice {
        let set = values(file);
        let gap = set.get(GAP).and_then(Value::as_f64).filter(|g| (0.0..=MOST).contains(g));
        Choice { on: set.get(ON).and_then(Value::as_bool).unwrap_or(false), gap: gap.unwrap_or(8.0) as i64 }
    }
}

type Told = Box<dyn Fn(bool)>;

thread_local! {
    static NOW: Cell<Option<Choice>> = const { Cell::new(None) };
    static TOLD: RefCell<Vec<Told>> = const { RefCell::new(Vec::new()) };
}

fn apply() {
    let new = Choice::read(&settings_path());
    if NOW.replace(Some(new)) != Some(new) {
        wayfire::set_options(json!({ "splash-tiling/gap": new.gap.to_string(), "splash-tiling/enabled": new.on.to_string() }));
        TOLD.with(|t| t.borrow().iter().for_each(|f| f(new.on)));
    }
}

/// `f` now, and whenever it is switched.
pub fn connect_changed(f: impl Fn(bool) + 'static) {
    f(NOW.get().is_some_and(|c| c.on));
    TOLD.with(|t| t.borrow_mut().push(Box::new(f)));
}

fn write(file: &Path, on: bool) -> Result<(), String> {
    let mut all = values(file);
    all.insert(ON.into(), on.into());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    glib::file_set_contents_full(file, format!("{text}\n").as_bytes(), glib::FileSetContentsFlags::CONSISTENT, 0o600).map_err(|e| e.to_string())
}

pub fn switch(on: bool) {
    if NOW.get().is_some_and(|c| c.on == on) {
        return;
    }
    if let Err(e) = write(&settings_path(), on) {
        eprintln!("splash-shell: cannot keep the tiling: {e}");
    }
    apply();
}

/// Applies the choice now, and when it changes.
pub fn follow() {
    apply();
    let file = gio::File::for_path(settings_path());
    if let Ok(m) = file.monitor(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
        let changed = debounced(200, apply);
        m.connect_changed(move |_, _, _, _| changed());
        // followed for as long as the shell runs
        std::mem::forget(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices() {
        let dir = std::env::temp_dir().join(format!("splash-tiling-{}", std::process::id()));
        let file = dir.join("settings/shell.json");
        assert_eq!(Choice::read(&file), Choice { on: false, gap: 8 });
        write(&file, true).unwrap();
        assert_eq!(Choice::read(&file), Choice { on: true, gap: 8 });
        // what else is in there stays
        std::fs::write(&file, r#"{"window-gap": 0, "desktop-icons": true, "window-tiling": true}"#).unwrap();
        write(&file, false).unwrap();
        assert_eq!((Choice::read(&file), &values(&file)["desktop-icons"]), (Choice { on: false, gap: 0 }, &json!(true)));
        std::fs::write(&file, r#"{"window-gap": 900, "window-tiling": "yes"}"#).unwrap();
        assert_eq!(Choice::read(&file), Choice { on: false, gap: 8 });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What Settings shows until something is chosen is what we do.
    #[test]
    fn same_defaults() {
        let declared: Value = serde_json::from_str(include_str!("../data/settings/com.splashos.Shell.json")).unwrap();
        let of = |key: &str| declared["groups"].as_array().unwrap().iter().flat_map(|g| g["settings"].as_array().unwrap()).find(|s| s["key"] == key).unwrap().clone();
        assert_eq!((&of(ON)["default"], &of(GAP)["default"], of(GAP)["max"].as_f64()), (&json!(false), &json!(8), Some(MOST)));
    }
}
