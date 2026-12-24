//! What can be made new: a folder, an empty text file, document or file,
//! and copies of the user's templates (~/Templates, XDG_TEMPLATES_DIR; a
//! folder in there is a menu of its own). The desktop (SplashShell) and
//! Files (SplashFiles) have the same copy of this file.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// A document without a word, for any office app. (An .odt of no bytes at
/// all is not one.)
const DOCUMENT: &[u8] = include_bytes!("../data/new/document.odt");
/// The target of the menu item that opens the folder with templates.
pub const TEMPLATES: &str = "templates";
/// How deep folders of templates go, and how many are shown of each.
const DEPTH: u32 = 3;
const MOST: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub enum New {
    Folder,
    Text,
    Document,
    Empty,
    Template(PathBuf),
}

impl New {
    /// From the target of a menu item.
    pub fn parse(target: &str) -> Option<New> {
        Some(match target {
            "folder" => New::Folder,
            "text" => New::Text,
            "document" => New::Document,
            "empty" => New::Empty,
            t => New::Template(t.strip_prefix("template:")?.into()),
        })
    }

    pub fn title(&self) -> &'static str {
        match self {
            New::Folder => "New Folder",
            New::Text => "New Text File",
            New::Document => "New Document",
            New::Empty | New::Template(_) => "New File",
        }
    }

    /// The name to start from.
    pub fn name(&self) -> String {
        match self {
            New::Text => "New Text File.txt".into(),
            New::Document => "New Document.odt".into(),
            New::Template(t) => t.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            _ => self.title().into(),
        }
    }

    /// Make it at `to`, where nothing may be yet.
    pub fn make(&self, to: &Path) -> io::Result<()> {
        let file = |mode| fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(to);
        match self {
            New::Folder => fs::create_dir(to),
            New::Text | New::Empty => file(0o666).map(|_| ()),
            New::Document => {
                let mut f = file(0o666)?;
                f.write_all(DOCUMENT).inspect_err(|_| drop(fs::remove_file(to)))
            }
            New::Template(from) => {
                let mut input = fs::File::open(from)?;
                // a script stays one, but a template that is read-only gives
                // a file that can be written
                let run = input.metadata()?.permissions().mode() & 0o111;
                let mut f = file(0o666 | run)?;
                io::copy(&mut input, &mut f).map(|_| ()).inspect_err(|_| drop(fs::remove_file(to)))
            }
        }
    }
}

/// Where the templates are. None when the user has switched them off, which
/// is done by pointing it at the home folder.
pub fn templates() -> Option<PathBuf> {
    let home = glib::home_dir();
    match glib::user_special_dir(glib::UserDirectory::Templates) {
        Some(d) if d == home => None,
        Some(d) => Some(d),
        None => Some(home.join("Templates")),
    }
}

/// "New File": the target of every item goes to the action `action`.
pub fn menu(action: &str, templates: Option<&Path>) -> gio::Menu {
    let menu = gio::Menu::new();
    let ours = gio::Menu::new();
    for (label, target) in [("_Text File…", "text"), ("_Document…", "document"), ("_Empty File…", "empty")] {
        ours.append_item(&item(label, action, target));
    }
    menu.append_section(None, &ours);
    let Some(dir) = templates else { return menu };
    let theirs = list(dir, action, DEPTH);
    menu.append_section(Some("Templates").filter(|_| theirs.n_items() > 0), &theirs);
    let last = gio::Menu::new();
    last.append_item(&item("_Open Templates Folder", action, TEMPLATES));
    menu.append_section(None, &last);
    menu
}

fn item(label: &str, action: &str, target: &str) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some(action), Some(&target.to_variant()));
    item
}

fn list(dir: &Path, action: &str, depth: u32) -> gio::Menu {
    let menu = gio::Menu::new();
    let mut all: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    all.retain(|p| !name(p).starts_with('.') && !name(p).ends_with('~'));
    all.sort_by_cached_key(|p| (!p.is_dir(), glib::FilenameCollationKey::from(name(p).as_str())));
    for p in all.into_iter().take(MOST) {
        // what follows a _ would be a key to press
        let label = |s: &str| s.replace('_', "__");
        if p.is_dir() {
            let inside = if depth > 1 { list(&p, action, depth - 1) } else { gio::Menu::new() };
            if inside.n_items() > 0 {
                menu.append_submenu(Some(&label(&name(&p))), &inside);
            }
        } else if let Some(path) = p.to_str().filter(|_| p.is_file()) {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            menu.append_item(&item(&format!("{}…", label(&stem)), action, &format!("template:{path}")));
        }
    }
    menu
}

/// What kind of file this is. GLib says of every file without a byte in it
/// that it is just that, and no app opens those: its name says more.
pub fn content_type(info: &gio::FileInfo) -> Option<String> {
    let kind = info.attribute_string("standard::content-type")?;
    if kind != "application/x-zerosize" {
        return Some(kind.into());
    }
    // a byte that says nothing: without any it is a text, whatever its name
    let (kind, _) = gio::content_type_guess(Some(info.name()), &[0]);
    Some(if kind == "application/octet-stream" { "text/plain".into() } else { kind.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splash-new-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// The labels and targets, folders with what is in them.
    fn text(m: &gio::MenuModel) -> Vec<String> {
        (0..m.n_items())
            .flat_map(|i| {
                let get = |a: &str| m.item_attribute_value(i, a, None).and_then(|v| v.str().map(String::from));
                let inside = ["section", "submenu"].iter().find_map(|l| m.item_link(i, l));
                let own = get("label").map(|l| format!("{l} {}", get("target").unwrap_or_default().rsplit('/').next().unwrap()));
                own.into_iter().chain(inside.iter().flat_map(text)).collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn makes_everything() {
        let d = temp("make");
        fs::write(d.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(d.join("run.sh"), fs::Permissions::from_mode(0o555)).unwrap();
        let template = New::Template(d.join("run.sh"));
        for (new, target) in [(New::Folder, "folder"), (New::Text, "text"), (New::Document, "document"), (New::Empty, "empty")] {
            assert_eq!(New::parse(target), Some(new.clone()));
            let to = d.join(new.name());
            new.make(&to).unwrap();
            assert_eq!(to.is_dir(), new == New::Folder);
            // never over something
            assert_eq!(new.make(&to).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        }
        assert_eq!(fs::read(d.join("New Document.odt")).unwrap(), DOCUMENT);
        assert_eq!(New::parse(&format!("template:{}/run.sh", d.display())), Some(template.clone()));
        assert_eq!((New::parse(TEMPLATES), New::parse("")), (None, None));
        assert_eq!(template.name(), "run.sh");
        assert!(template.make(&d.join("run.sh")).is_err());
        template.make(&d.join("copy.sh")).unwrap();
        let mode = d.join("copy.sh").metadata().unwrap().permissions().mode();
        assert_eq!((mode & 0o700, fs::read_to_string(d.join("copy.sh")).unwrap().as_str()), (0o700, "#!/bin/sh\n"));
        // it is gone
        assert!(New::Template(d.join("none")).make(&d.join("x")).is_err() && !d.join("x").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_menu() {
        let d = temp("menu");
        let ours = ["_Text File… text", "_Document… document", "_Empty File… empty"];
        assert_eq!(text(menu("a.new", None).upcast_ref()), ours);
        let last = "_Open Templates Folder templates";
        assert_eq!(text(menu("a.new", Some(&d.join("none"))).upcast_ref()), [&ours[..], &[last]].concat());
        for f in ["Work/Bill.ods", "Work/deep/er/too deep.txt", "Letter 10.odt", "Letter 2.odt", "my_page.html", ".hidden", "old.txt~"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "").unwrap();
        }
        fs::create_dir(d.join("Nothing")).unwrap();
        std::os::unix::fs::symlink("/nowhere", d.join("broken")).unwrap();
        let theirs = ["Templates ", "Work ", "Bill… Bill.ods", "Letter 2… Letter 2.odt", "Letter 10… Letter 10.odt", "my__page… my_page.html"];
        assert_eq!(text(menu("a.new", Some(&d)).upcast_ref()), [&ours[..], &theirs, &[last]].concat());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn empty_files_have_a_kind() {
        let d = temp("kind");
        let kind = |name: &str, text: &str| {
            fs::write(d.join(name), text).unwrap();
            let i = gio::File::for_path(d.join(name)).query_info("standard::*", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).unwrap();
            content_type(&i).unwrap()
        };
        assert_eq!((kind("a.txt", "").as_str(), kind("none", "").as_str(), kind("b.png", "").as_str()), ("text/plain", "text/plain", "image/png"));
        assert_eq!(kind("c", "%PDF-1.4\n"), "application/pdf");
        fs::remove_dir_all(d).unwrap();
    }
}
