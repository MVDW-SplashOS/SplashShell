//! Asking for the name of something in a folder. The background has no
//! keyboard, so this is a window of its own.

use adw::prelude::*;
use gtk::glib;
use std::path::{Path, PathBuf};

/// The path or a free one like it: "notes (2).txt".
pub fn free_name(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = split_name(&name);
    let more = (2..).map(|n| path.with_file_name(format!("{stem} ({n}){ext}")));
    std::iter::once(path.to_path_buf()).chain(more).find(|p| p.symlink_metadata().is_err()).expect("a free name")
}

/// "notes.txt" is ("notes", ".txt").
fn split_name(name: &str) -> (&str, &str) {
    name.split_at(name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len()))
}

/// Why a name cannot be used; None: it can.
fn bad_name(name: &str, dir: &Path, old: Option<&str>) -> Option<&'static str> {
    match name {
        _ if Some(name) == old => None,
        "" => Some(""),
        "." | ".." => Some("This name has a special meaning"),
        n if n.starts_with('.') => Some("The desktop does not show names that start with a dot"),
        n if n.contains('/') => Some("A name cannot contain “/”"),
        n if n.len() > 255 => Some("The name is too long"),
        n if dir.join(n).symlink_metadata().is_ok() => Some("There is something with this name already"),
        _ => None,
    }
}

/// `f` gets a name that is free in `dir`. `old`: what it is called now.
pub fn name(title: &str, yes: &str, dir: &Path, name: &str, old: Option<&str>, f: impl FnOnce(String) + 'static) {
    let entry = gtk::Entry::builder().text(name).activates_default(true).build();
    let problem = gtk::Label::builder().wrap(true).css_classes(["error", "caption"]).build();
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    content.append(&entry);
    content.append(&problem);
    let dialog = adw::AlertDialog::new(Some(title), None);
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[("cancel", "_Cancel"), ("yes", yes)]);
    dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("yes"));
    dialog.set_close_response("cancel");
    let check = {
        let (dialog, dir, old) = (dialog.downgrade(), dir.to_path_buf(), old.map(String::from));
        move |entry: &gtk::Entry| {
            let bad = bad_name(&entry.text(), &dir, old.as_deref());
            problem.set_label(bad.unwrap_or(""));
            problem.set_visible(bad.is_some_and(|b| !b.is_empty()));
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled("yes", bad.is_none());
            }
        }
    };
    check(&entry);
    entry.connect_changed(check);
    // the name, without the extension
    let stem = split_name(name).0.chars().count() as i32;
    let e = entry.clone();
    dialog.connect_map(move |_| {
        let e = e.clone();
        glib::idle_add_local_once(move || {
            e.grab_focus();
            e.select_region(0, stem);
        });
    });
    let f = std::cell::Cell::new(Some(f));
    dialog.connect_response(Some("yes"), move |_, _| {
        if let Some(f) = f.take() {
            f(entry.text().to_string());
        }
    });
    dialog.present(None::<&gtk::Widget>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let d = std::env::temp_dir().join(format!("splash-ask-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(free_name(&d.join("a.txt")), d.join("a.txt"));
        for f in ["a.txt", "a (2).txt", "New Folder"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        assert_eq!(free_name(&d.join("a.txt")), d.join("a (3).txt"));
        assert_eq!(free_name(&d.join("New Folder")), d.join("New Folder (2)"));
        assert_eq!(split_name(".profile"), (".profile", ""));
        for bad in ["", ".", "..", ".x", "a/b", "a.txt", &"x".repeat(256)] {
            assert!(bad_name(bad, &d, None).is_some(), "{bad}");
        }
        assert!(bad_name("a.txt", &d, Some("a.txt")).is_none() && bad_name("b c.txt", &d, None).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }
}
