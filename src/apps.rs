//! Installed applications: the dash favorites, the app grid and search.

use gtk::gio;
use gtk::prelude::*;

/// Default dash favorites, each the first installed of its alternatives
/// (a slot with none installed is left out).
const FAVORITES: &[&[&str]] = &[&[TERMINAL], SETTINGS];

/// Ghostty, the SplashOS terminal.
const TERMINAL: &str = "com.mitchellh.ghostty.desktop";

/// SplashOS Settings (updates, appearance, ...).
const SETTINGS: &[&str] = &["com.splashos.Settings.desktop"];

fn first_installed(ids: &[&str]) -> Option<gio::DesktopAppInfo> {
    ids.iter().find_map(|id| gio::DesktopAppInfo::new(id))
}

pub fn favorites() -> Vec<gio::DesktopAppInfo> {
    FAVORITES.iter().filter_map(|ids| first_installed(ids)).collect()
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

/// Apps whose name, id, keywords or description match the query.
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
                let mut extra = a.id().map(|s| s.to_lowercase()).unwrap_or_default();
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
                if extra.contains(&q) {
                    2
                } else {
                    return None;
                }
            };
            Some((score, a))
        })
        .collect();
    scored.sort_by_key(|(s, a)| (*s, a.display_name().to_lowercase()));
    scored.into_iter().map(|(_, a)| a).collect()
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
        desktop(&apps, "com.mitchellh.ghostty", "Name=Ghostty\nKeywords=terminal;tty;pty;\nStartupWMClass=com.mitchellh.ghostty");
        desktop(&apps, "org.example.Editor", "Name=Text Editor\nComment=Write ghostly notes");
        desktop(&apps, "org.example.Ghosts", "Name=Ghosts Prize");
        desktop(&apps, "org.example.Hidden", "Name=Ghostty Hidden\nNoDisplay=true");
        desktop(&apps, "com.splashos.Settings", "Name=Settings\nNoDisplay=true");
        std::env::set_var("XDG_DATA_DIRS", &root);
        std::env::set_var("XDG_DATA_HOME", root.join("home"));

        let names = |v: Vec<gio::AppInfo>| v.iter().map(|a| a.display_name().to_string()).collect::<Vec<_>>();
        assert_eq!(names(all()), ["Ghosts Prize", "Ghostty", "Text Editor"]);
        // prefix > substring > id/keywords/description, then by name
        assert_eq!(names(search("ghost")), ["Ghosts Prize", "Ghostty", "Text Editor"]);
        assert_eq!(names(search("host")), ["Ghosts Prize", "Ghostty", "Text Editor"]);
        assert_eq!(names(search("terminal")), ["Ghostty"]);
        assert_eq!(names(search("example")), ["Ghosts Prize", "Text Editor"]);
        assert!(search("  ").is_empty());
        assert!(search("zzz").is_empty());

        // the terminal, then Settings (hidden from the grid, still a favorite)
        let favs = favorites();
        assert_eq!(names(favs.iter().map(|a| a.clone().upcast()).collect()), ["Ghostty", "Settings"]);
        assert_eq!(settings().unwrap().display_name(), "Settings");
        // the first installed alternative wins
        let pick = first_installed(&["org.example.Missing.desktop", "org.example.Editor.desktop", "com.mitchellh.ghostty.desktop"]);
        assert_eq!(pick.unwrap().display_name(), "Text Editor");
        assert!(first_installed(&["org.example.Missing.desktop"]).is_none());
        let terminal: gio::AppInfo = favs[0].clone().upcast();
        assert!(matches(&terminal, "com.mitchellh.ghostty"));
        assert!(matches(&terminal, "COM.MITCHELLH.GHOSTTY"), "StartupWMClass, any case");
        assert!(!matches(&terminal, "firefox"));
        assert!(!matches(&terminal, ""));
        let editor = all().into_iter().find(|a| a.display_name() == "Text Editor").unwrap();
        assert!(!matches(&editor, "com.mitchellh.ghostty"), "no StartupWMClass");
        let _ = std::fs::remove_dir_all(&root);
    }
}
