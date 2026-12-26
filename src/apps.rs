//! Installed applications: the dash favorites, the app grid and search.

use gtk::gio;
use gtk::prelude::*;

/// Default dash favorites, each the first installed of its alternatives
/// (a slot with none installed is left out).
const FAVORITES: &[&[&str]] = &[
    &["com.splashos.Surf.desktop"],
    &["com.splashos.Files.desktop"],
    &["com.splashos.Media.desktop"],
    &["com.splashos.Store.desktop"],
    &[TERMINAL],
    SETTINGS,
];

const TERMINAL: &str = "com.splashos.Terminal.desktop";

/// The terminal before that, which may still be pinned.
const OLD_TERMINAL: &str = "com.mitchellh.ghostty.desktop";

/// SplashOS Settings (updates, appearance, ...).
const SETTINGS: &[&str] = &["com.splashos.Settings.desktop"];

fn first_installed(ids: &[&str]) -> Option<gio::DesktopAppInfo> {
    ids.iter().find_map(|id| gio::DesktopAppInfo::new(id))
}

/// The user's dash favorites (Pin to Dash / Unpin): desktop file ids, one
/// per line, in ~/.config/splash-shell/favorites. Until the first change
/// the defaults (FAVORITES) are used.
fn favorites_file() -> std::path::PathBuf {
    config_dir().join("favorites")
}

/// Where the shell keeps what the user arranged.
pub fn config_dir() -> std::path::PathBuf {
    user_config().join("splash-shell")
}

pub fn user_config() -> std::path::PathBuf {
    // XDG_CONFIG_HOME read here, not through GLib (which caches it)
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(gtk::glib::user_config_dir)
}

fn favorite_ids() -> Vec<String> {
    match std::fs::read_to_string(favorites_file()) {
        Ok(text) => {
            let mut ids: Vec<String> = Vec::new();
            for id in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let id = if id == OLD_TERMINAL { TERMINAL } else { id };
                if !ids.iter().any(|i| i == id) {
                    ids.push(id.into());
                }
            }
            ids
        }
        Err(_) => FAVORITES
            .iter()
            .filter_map(|ids| first_installed(ids))
            .filter_map(|a| a.id().map(|s| s.to_string()))
            .collect(),
    }
}

/// To its window, or start it.
pub fn show(app: &gio::AppInfo) {
    match crate::wayfire::list_views().iter().find(|v| matches(app, &v.app_id)) {
        Some(v) => crate::wayfire::focus_view(v.id),
        None => launch(app),
    }
}

pub fn favorites() -> Vec<gio::DesktopAppInfo> {
    favorite_ids().iter().filter_map(|id| gio::DesktopAppInfo::new(id)).collect()
}

pub fn is_favorite(app: &gio::AppInfo) -> bool {
    app.id().is_some_and(|id| favorite_ids().iter().any(|f| *f == id.as_str()))
}

/// Pin `app` to the end of the dash, or unpin it.
pub fn set_favorite(app: &gio::AppInfo, pinned: bool) {
    let Some(id) = app.id().map(|s| s.to_string()) else { return };
    let mut ids = favorite_ids();
    ids.retain(|f| *f != id);
    if pinned {
        ids.push(id);
    }
    let path = favorites_file();
    let result = path
        .parent()
        .map(std::fs::create_dir_all)
        .unwrap_or(Ok(()))
        .and_then(|_| std::fs::write(&path, ids.join("\n") + "\n"));
    if let Err(e) = result {
        eprintln!("splash-shell: cannot save favorites to {}: {e}", path.display());
    }
}

/// The Settings app (the quick settings' gear button).
pub fn settings() -> Option<gio::AppInfo> {
    first_installed(SETTINGS).map(|a| a.upcast())
}

/// Every app that wants to be shown in menus, by name.
pub fn all() -> Vec<gio::AppInfo> {
    let mut apps: Vec<gio::AppInfo> = gio::AppInfo::all()
        .into_iter()
        .filter(|a| a.should_show())
        .collect();
    apps.sort_by_key(|a| a.display_name().to_lowercase());
    apps
}

/// `q` is in it, at the beginning of a word: a cat is not in "application".
fn begins_a_word(text: &str, q: &str) -> bool {
    text.match_indices(q).any(|(i, _)| !text[..i].ends_with(char::is_alphanumeric))
}

/// Apps whose name, id, keywords or description match the query; when there
/// are none, those with a name or keyword it looks like a mistyped one of.
pub fn search(query: &str) -> Vec<gio::AppInfo> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u8, gio::AppInfo)> = all()
        .into_iter()
        .filter_map(|a| {
            let name = a.display_name().to_lowercase();
            let score = if name.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else {
                let mut extra = a.id().map(|s| s.to_lowercase().trim_end_matches(".desktop").to_string()).unwrap_or_default();
                if let Some(d) = a.downcast_ref::<gio::DesktopAppInfo>() {
                    for k in d.keywords() {
                        extra.push(' ');
                        extra.push_str(&k.to_lowercase());
                    }
                }
                if let Some(desc) = a.description() {
                    extra.push(' ');
                    extra.push_str(&desc.to_lowercase());
                }
                if begins_a_word(&extra, &q) {
                    2
                } else {
                    return None;
                }
            };
            Some((score, a))
        })
        .collect();
    if scored.is_empty() {
        scored = all().into_iter().filter_map(|a| Some((mistyped(&a, &q)?, a))).collect();
    }
    scored.sort_by_key(|(s, a)| (*s, a.display_name().to_lowercase()));
    scored.into_iter().map(|(_, a)| a).collect()
}

/// How many letters are wrong, when every word of the query is like one of the
/// app's; a mistake in a keyword counts for more than any in the name.
fn mistyped(app: &gio::AppInfo, q: &str) -> Option<u8> {
    use splash_search_client::typo::wrong;
    let keywords = app.downcast_ref::<gio::DesktopAppInfo>().map(|d| d.keywords().join(" ").to_lowercase()).unwrap_or_default();
    let name = app.display_name().to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut all = 0;
    for (i, typed) in words.iter().enumerate() {
        // (the last one is still being typed)
        let least = |text: &str| text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).filter_map(|w| wrong(typed, w, false).or_else(|| if i + 1 == words.len() { wrong(typed, w, true) } else { None })).min();
        all += least(&name).or_else(|| least(&keywords).map(|n| n + 10))?;
    }
    Some(all.min(255) as u8)
}

/// Does a Wayland app-id belong to this app?
pub fn matches(app: &gio::AppInfo, app_id: &str) -> bool {
    if app_id.is_empty() {
        return false;
    }
    let id = app.id().map(|s| s.to_string()).unwrap_or_default();
    let id = id.trim_end_matches(".desktop");
    if id.eq_ignore_ascii_case(app_id) {
        return true;
    }
    app.downcast_ref::<gio::DesktopAppInfo>()
        .and_then(|d| d.startup_wm_class())
        .is_some_and(|c| c.eq_ignore_ascii_case(app_id))
}

pub fn launch(app: &gio::AppInfo) {
    let ctx = gtk::gdk::Display::default().map(|d| d.app_launch_context());
    if let Err(e) = app.launch(&[], ctx.as_ref()) {
        eprintln!("splash-shell: cannot launch {}: {e}", app.display_name());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(dir: &std::path::Path, id: &str, body: &str) {
        std::fs::write(
            dir.join(format!("{id}.desktop")),
            format!("[Desktop Entry]\nType=Application\nExec=true\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn search_and_match() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("splash-apps-test-{}", std::process::id()));
        let apps = root.join("applications");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "com.splashos.Terminal", "Name=Terminal\nKeywords=terminal;tty;pty;\nStartupWMClass=com.splashos.Terminal");
        desktop(&apps, "org.example.Editor", "Name=Text Editor\nComment=Write ghostly notes\nKeywords=drawing;");
        desktop(&apps, "org.example.Ghosts", "Name=Ghosts Prize");
        desktop(&apps, "org.example.Hidden", "Name=Ghost Hidden\nNoDisplay=true");
        desktop(&apps, "com.splashos.Settings", "Name=Settings\nNoDisplay=true");
        // GLib finds the types of files there, once: other tests read pictures
        gio::content_type_guess(Some("a.png"), &[]);
        std::env::set_var("XDG_DATA_DIRS", &root);
        std::env::set_var("XDG_DATA_HOME", root.join("home"));

        let names = |v: Vec<gio::AppInfo>| v.iter().map(|a| a.display_name().to_string()).collect::<Vec<_>>();
        assert_eq!(names(all()), ["Ghosts Prize", "Terminal", "Text Editor"]);
        // prefix > substring > id/keywords/description, then by name
        assert_eq!(names(search("ghost")), ["Ghosts Prize", "Text Editor"]);
        // in the middle of a word only in the name
        assert_eq!(names(search("host")), ["Ghosts Prize"]);
        assert!(search("desktop").is_empty());
        assert_eq!(names(search("terminal")), ["Terminal"]);
        assert_eq!(names(search("example")), ["Ghosts Prize", "Text Editor"]);
        assert!(search("  ").is_empty());
        assert!(search("zzz").is_empty());
        // not typed quite right: in the name, then in a keyword
        for (typed, app) in [("temrinal", "Terminal"), ("termnial", "Terminal"), ("terminl", "Terminal"), ("temri", "Terminal"), ("text edtior", "Text Editor"), ("Edtor", "Text Editor")] {
            assert_eq!(names(search(typed)), [app], "{typed}");
        }
        assert_eq!(names(search("drwaing")), ["Text Editor"]);
        // another word is not a mistake
        for other in ["tax", "next", "ghastly", "price", "zebra crossing", "text zebra"] {
            assert!(search(other).is_empty(), "{other}");
        }

        // the terminal, then Settings (hidden from the grid, still a favorite)
        let favs = favorites();
        assert_eq!(names(favs.iter().map(|a| a.clone().upcast()).collect()), ["Terminal", "Settings"]);
        assert_eq!(settings().unwrap().display_name(), "Settings");
        // the first installed alternative wins
        let pick = first_installed(&["org.example.Missing.desktop", "org.example.Editor.desktop", "com.splashos.Terminal.desktop"]);
        assert_eq!(pick.unwrap().display_name(), "Text Editor");
        assert!(first_installed(&["org.example.Missing.desktop"]).is_none());
        // pinning and unpinning, saved in the user's config
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        let editor_app = all().into_iter().find(|a| a.display_name() == "Text Editor").unwrap();
        assert!(!is_favorite(&editor_app));
        set_favorite(&editor_app, true);
        assert!(is_favorite(&editor_app));
        assert_eq!(names(favorites().iter().map(|a| a.clone().upcast()).collect()), ["Terminal", "Settings", "Text Editor"]);
        let settings_app: gio::AppInfo = favs[1].clone().upcast();
        set_favorite(&settings_app, false);
        assert_eq!(names(favorites().iter().map(|a| a.clone().upcast()).collect()), ["Terminal", "Text Editor"]);
        // the terminal of before, still pinned: ours, once
        std::fs::write(favorites_file(), format!("{OLD_TERMINAL}\norg.example.Editor.desktop\n{TERMINAL}\n")).unwrap();
        assert_eq!(favorite_ids(), [TERMINAL, "org.example.Editor.desktop"]);
        std::env::remove_var("XDG_CONFIG_HOME");
        let terminal: gio::AppInfo = favs[0].clone().upcast();
        assert!(matches(&terminal, "com.splashos.Terminal"));
        assert!(matches(&terminal, "COM.SPLASHOS.TERMINAL"), "StartupWMClass, any case");
        assert!(!matches(&terminal, "firefox"));
        assert!(!matches(&terminal, ""));
        let editor = all().into_iter().find(|a| a.display_name() == "Text Editor").unwrap();
        assert!(!matches(&editor, "com.splashos.Terminal"), "no StartupWMClass");
        let _ = std::fs::remove_dir_all(&root);
    }
}
