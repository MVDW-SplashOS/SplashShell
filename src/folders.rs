//! Folders in the app grid: which apps are together under which name, kept
//! in ~/.config/splash-shell/folders.json. The grid itself is appgrid.rs.
//!
//! A name is there once, so it is what a folder is known by. An app that is
//! not installed (any more) stays in its folder: an update may bring it back.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub name: String,
    /// desktop file ids
    pub apps: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folders {
    list: Vec<Folder>,
}

/// What has a place in the grid.
#[derive(Clone, Debug, PartialEq)]
pub enum Item<T> {
    Folder(String, Vec<T>),
    App(T),
}

pub fn path() -> PathBuf {
    crate::apps::config_dir().join("folders.json")
}

impl Folders {
    /// A missing or damaged file is no folders.
    pub fn load(path: &Path) -> Folders {
        let list: Vec<Folder> = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        // one written by hand may have names or apps twice
        let mut folders = Folders::default();
        for f in list {
            folders.create(&f.name, &f.apps);
        }
        folders
    }

    /// The new file takes the place of the old one in one step.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let new = path.with_extension("new");
        std::fs::write(&new, format!("{:#}\n", serde_json::json!(self.list)))?;
        std::fs::rename(new, path)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|f| f.name.as_str())
    }

    /// The folder an app is in.
    pub fn of(&self, app: &str) -> Option<&str> {
        self.list.iter().find(|f| f.apps.iter().any(|a| a == app)).map(|f| f.name.as_str())
    }

    /// A new folder of these apps; the name it got.
    pub fn create(&mut self, name: &str, apps: &[String]) -> String {
        let name = self.unused(name, None);
        self.list.push(Folder { name: name.clone(), apps: Vec::new() });
        for app in apps {
            self.add(&name, app);
        }
        self.tidy();
        name
    }

    /// Put an app in a folder, out of the one it was in.
    pub fn add(&mut self, name: &str, app: &str) {
        if self.of(app) == Some(name) || !self.names().any(|n| n == name) {
            return;
        }
        for f in &mut self.list {
            f.apps.retain(|a| a != app);
            if f.name == name {
                f.apps.push(app.into());
            }
        }
        self.tidy();
    }

    /// Back to the grid. The last one takes the folder with it.
    pub fn remove(&mut self, app: &str) {
        for f in &mut self.list {
            f.apps.retain(|a| a != app);
        }
        self.tidy();
    }

    /// The name it got; the old one when the new one is empty.
    pub fn rename(&mut self, from: &str, to: &str) -> String {
        if to.trim().is_empty() {
            return from.into();
        }
        let to = self.unused(to, Some(from));
        if let Some(f) = self.list.iter_mut().find(|f| f.name == from) {
            f.name = to.clone();
        }
        to
    }

    /// All of its apps go back to the grid.
    pub fn dissolve(&mut self, name: &str) {
        self.list.retain(|f| f.name != name);
    }

    fn tidy(&mut self) {
        self.list.retain(|f| !f.apps.is_empty());
    }

    /// `name`, or with a number when another than `except` has it.
    fn unused(&self, name: &str, except: Option<&str>) -> String {
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NAME).collect();
        let name = if name.is_empty() { "New Folder".to_string() } else { name };
        let taken = |n: &str| self.names().any(|x| x == n && Some(x) != except);
        if !taken(&name) {
            return name;
        }
        (2..).map(|i| format!("{name} {i}")).find(|n| !taken(n)).unwrap_or(name)
    }

    /// The grid: first the folders by name, then the apps in no folder, in
    /// the order they came. A folder with nothing installed is not shown.
    pub fn items<T: Clone>(&self, apps: &[T], id: impl Fn(&T) -> String) -> Vec<Item<T>> {
        let mut folders: Vec<&Folder> = self.list.iter().collect();
        folders.sort_by_key(|f| f.name.to_lowercase());
        let inside = folders.into_iter().map(|f| Item::Folder(f.name.clone(), apps.iter().filter(|a| f.apps.contains(&id(a))).cloned().collect()));
        let loose = apps.iter().filter(|a| self.of(&id(a)).is_none()).cloned().map(Item::App);
        inside.filter(|i| !matches!(i, Item::Folder(_, apps) if apps.is_empty())).chain(loose).collect()
    }
}

/// A name for a folder of apps with these categories (the Categories of
/// their desktop files): of the first kind that all of them are.
pub fn suggest(categories: &[String]) -> &'static str {
    const KINDS: [(&str, &str); 9] = [
        ("Game", "Games"),
        ("Development", "Development"),
        ("Graphics", "Graphics"),
        ("AudioVideo", "Sound & Video"),
        ("Office", "Office"),
        ("Education", "Education"),
        ("Network", "Internet"),
        ("Utility", "Utilities"),
        ("System", "System"),
    ];
    let all = |kind: &str| !categories.is_empty() && categories.iter().all(|c| c.split(';').any(|c| c == kind));
    KINDS.iter().find(|(kind, _)| all(kind)).map_or("New Folder", |(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn apps_move_between_folders() {
        let mut f = Folders::default();
        assert_eq!(f.create("Games", &ids("chess go")), "Games");
        assert_eq!(f.create(" Games ", &ids("go tetris")), "Games 2");
        assert_eq!((f.of("chess"), f.of("go"), f.of("mail")), (Some("Games"), Some("Games 2"), None));
        // already there, and no such folder
        let before = f.clone();
        f.add("Games", "chess");
        f.add("Nope", "chess");
        assert_eq!(f, before);
        // the last one out takes the folder with it
        f.add("Games 2", "chess");
        assert_eq!(f.names().collect::<Vec<_>>(), ["Games 2"]);
        f.remove("go");
        assert_eq!(f.of("go"), None);
        f.dissolve("Games 2");
        assert_eq!(f, Folders::default());
        // of nothing
        f.create("Empty", &[]);
        assert_eq!(f, Folders::default());
    }

    #[test]
    fn names() {
        let mut f = Folders::default();
        assert_eq!(f.create("  ", &ids("a")), "New Folder");
        f.create("Work", &ids("b"));
        assert_eq!(f.rename("New Folder", " "), "New Folder");
        assert_eq!(f.rename("New Folder", "Work"), "Work 2");
        assert_eq!(f.rename("Work", "Work"), "Work");
        assert_eq!(f.rename("Work", " Paid \n work"), "Paid work");
        assert_eq!(f.rename("Paid work", &"x".repeat(500)).len(), MAX_NAME);
        assert_eq!(f.of("a"), Some("Work 2"));
        // one that is gone
        f.rename("Gone", "Here");
        assert!(!f.names().any(|n| n == "Here"));
    }

    #[test]
    fn what_the_grid_has() {
        let mut f = Folders::default();
        f.create("work", &ids("mail gone"));
        f.create("Games", &ids("tetris chess"));
        f.create("Old", &ids("gone2"));
        let apps = ids("browser chess mail tetris");
        assert_eq!(
            f.items(&apps, |a| a.clone()),
            [Item::Folder("Games".into(), ids("chess tetris")), Item::Folder("work".into(), ids("mail")), Item::App("browser".into())]
        );
    }

    #[test]
    fn kept() {
        let dir = std::env::temp_dir().join(format!("splash-folders-{}", std::process::id()));
        let file = dir.join("a/folders.json");
        assert_eq!(Folders::load(&file), Folders::default());
        let mut f = Folders::default();
        f.create("Games \"&\" more", &ids("chess go"));
        f.save(&file).unwrap();
        assert_eq!(Folders::load(&file), f);
        // by hand: the same name and app twice
        std::fs::write(&file, r#"[{"name": "A", "apps": ["x", "x"]}, {"name": "A", "apps": ["y", "x"]}]"#).unwrap();
        let f = Folders::load(&file);
        assert_eq!((f.names().collect::<Vec<_>>(), f.of("x")), (vec!["A 2"], Some("A 2")));
        std::fs::write(&file, "{oops").unwrap();
        assert_eq!(Folders::load(&file), Folders::default());
        // where nothing can be written
        assert!(f.save(&file.join("below/a/file")).is_err());
        assert!(f.save(Path::new("/")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(path().ends_with("splash-shell/folders.json"));
    }

    #[test]
    fn suggestions() {
        assert_eq!(suggest(&["Game;".into(), "GTK;Game;".into()]), "Games");
        assert_eq!(suggest(&["AudioVideo;Graphics;".into(), "AudioVideo".into()]), "Sound & Video");
        assert_eq!(suggest(&["Game;".into(), "Office;".into()]), "New Folder");
        assert_eq!(suggest(&[]), "New Folder");
    }
}
