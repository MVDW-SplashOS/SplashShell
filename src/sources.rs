//! What the system knows, for the scripts of icons and widgets
//! (`const NEEDS = ["battery"]`, then `ctx.battery`). The parts of the
//! shell that follow it anyway publish it here; nobody is told that it
//! changed, since a script is drawn again soon enough.
//!
//! What says something about the user is private: the field stays empty
//! until they allow it, per app, kept in
//! ~/.config/splash-shell/widget-permissions (`<app> <source>` lines).

use gtk::glib;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

/// The private ones, and what an app gets with them.
pub const PRIVATE: [(&str, &str); 1] = [("media", "See What Is Playing")];

thread_local! {
    static VALUES: RefCell<HashMap<&'static str, Value>> = RefCell::default();
    static ALLOWED: RefCell<BTreeSet<(String, String)>> = RefCell::new(read(&std::fs::read_to_string(file()).unwrap_or_default()));
}

fn file() -> PathBuf {
    glib::user_config_dir().join("splash-shell").join("widget-permissions")
}

fn read(text: &str) -> BTreeSet<(String, String)> {
    text.lines().filter_map(|l| l.trim().split_once(' ')).map(|(a, s)| (a.into(), s.trim().into())).collect()
}

pub fn publish(source: &'static str, value: Value) {
    VALUES.with_borrow_mut(|v| v.insert(source, value));
}

/// What `app` gets of what it needs.
pub fn get(app: &str, needs: &[String]) -> Vec<(String, Value)> {
    VALUES.with_borrow(|v| {
        needs.iter().filter(|n| !is_private(n) || is_allowed(app, n)).filter_map(|n| v.get(n.as_str()).map(|v| (n.clone(), v.clone()))).collect()
    })
}

fn is_private(source: &str) -> bool {
    PRIVATE.iter().any(|(p, _)| *p == source)
}

pub fn is_allowed(app: &str, source: &str) -> bool {
    ALLOWED.with_borrow(|a| a.contains(&(app.to_string(), source.to_string())))
}

pub fn set_allowed(app: &str, source: &str, on: bool) {
    let text = ALLOWED.with_borrow_mut(|a| {
        let entry = (app.to_string(), source.to_string());
        if on {
            a.insert(entry);
        } else {
            a.remove(&entry);
        }
        a.iter().map(|(a, s)| format!("{a} {s}\n")).collect::<String>()
    });
    crate::widgets::save(&file(), &text);
}

/// The private sources among `needs`: name, what it gives, allowed now.
pub fn private<'a>(app: &'a str, needs: &'a [String]) -> impl Iterator<Item = (&'static str, &'static str, bool)> + 'a {
    PRIVATE.iter().filter(|(p, _)| needs.iter().any(|n| n == p)).map(move |(p, label)| (*p, *label, is_allowed(app, p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ones_need_permission() {
        publish("battery", serde_json::json!({ "level": 0.5 }));
        publish("media", serde_json::json!({ "title": "x" }));
        let needs = ["battery", "media", "unheard-of"].map(String::from);
        let names = |app| get(app, &needs).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(names("org.x.A"), ["battery"]);
        ALLOWED.with_borrow_mut(|a| *a = read("org.x.A media\nnonsense\n"));
        assert_eq!(names("org.x.A"), ["battery", "media"]);
        assert_eq!(names("org.x.B"), ["battery"]);
        assert_eq!(private("org.x.A", &needs).collect::<Vec<_>>(), [("media", "See What Is Playing", true)]);
        // what was not asked for is not given
        assert!(get("org.x.A", &[]).is_empty());
    }
}
