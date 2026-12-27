//! Copying and pasting with Super+C and Super+V, as on a Mac, or only with the
//! apps' own Ctrl keys: Settings › Keyboard. The splash-windows plugin does it.

use crate::desktopicons::settings_path;
use crate::system::debounced;
use crate::{tiling, wayfire};
use gtk::prelude::*;
use gtk::gio;
use serde_json::{Map, Value};
use std::cell::Cell;

/// Written by Settings (its src/panels/keyboard.rs): "super" or "ctrl".
const KEY: &str = "copy-paste-keys";
const BINDINGS: [(&str, &str); 3] = [("copy", "KEY_C"), ("cut", "KEY_X"), ("paste", "KEY_V")];

thread_local! {
    static NOW: Cell<Option<bool>> = const { Cell::new(None) };
}

fn with_super(set: &Map<String, Value>) -> bool {
    set.get(KEY).and_then(Value::as_str) != Some("ctrl")
}

fn options(with_super: bool) -> Value {
    BINDINGS.iter().map(|(what, key)| (format!("splash-windows/{what}"), if with_super { format!("<super> {key}") } else { "none".into() }.into())).collect::<Map<_, _>>().into()
}

fn apply() {
    let new = with_super(&tiling::values(&settings_path()));
    // keys of its own in wayfire.ini stay until something is chosen
    if NOW.replace(Some(new)).unwrap_or(true) != new {
        wayfire::set_options(options(new));
    }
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
    use serde_json::json;

    #[test]
    fn choices() {
        let set = |v: Value| with_super(v.as_object().unwrap());
        assert!(set(json!({})) && set(json!({ KEY: "super" })) && set(json!({ KEY: 1 })));
        assert!(!set(json!({ KEY: "ctrl" })));
        assert_eq!(options(true)["splash-windows/paste"], "<super> KEY_V");
        assert_eq!(options(false), json!({ "splash-windows/copy": "none", "splash-windows/cut": "none", "splash-windows/paste": "none" }));
        // what the plugin does until something is chosen
        let plugin = include_str!("../plugin/splash-windows.xml");
        assert!(BINDINGS.iter().all(|(_, key)| plugin.contains(&format!("&lt;super&gt; {key}<"))));
    }
}
