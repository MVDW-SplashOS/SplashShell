//! The wallpaper: Bing's image of the day, shared by the login screen and
//! the desktop background.
//!
//! `splash-shell --update-wallpaper` (run by a systemd timer as the
//! greeter user once the network is up) picks the newest nature-looking
//! image of Bing's last eight, downloads its UHD version and stores it as
//! <dir>/current.jpg + current.json. Both show whatever is cached, so they
//! never wait for the network, and pick up a new image when it lands
//! (`watch`).

use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

const ARCHIVE_URL: &str = "https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&mkt=en-US";
/// Written by the greeter user, read by everyone.
const DEFAULT_DIR: &str = "/var/lib/splashos/wallpaper";

/// Words that mark a landscape / nature photo in Bing's titles and credits.
const NATURE: &[&str] = &[
    "national park", "nature", "forest", "wood", "mountain", "alps", "peak", "valley", "canyon",
    "glacier", "fjord", "lake", "river", "falls", "waterfall", "coast", "beach", "bay", "island",
    "ocean", "sea", "waves", "reef", "desert", "dune", "meadow", "field", "flower", "bloom",
    "tree", "cedar", "autumn", "foliage", "frost", "snow", "winter", "aurora", "northern lights",
    "sunrise", "sunset", "wildlife", "reserve", "volcano", "cliff", "lagoon", "marsh", "prairie",
    "owl", "whale", "fox", "bear", "deer", "bird", "penguin",
];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Meta {
    pub urlbase: String,
    pub title: String,
    pub copyright: String,
    pub startdate: String,
}

#[derive(Deserialize)]
struct Archive {
    images: Vec<Meta>,
}

/// SPLASH_GREETER_WALLPAPER_DIR overrides it (development, tests).
pub fn dir() -> PathBuf {
    std::env::var("SPLASH_GREETER_WALLPAPER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_DIR))
}

pub fn image_path() -> PathBuf {
    dir().join("current.jpg")
}

pub fn meta_path() -> PathBuf {
    dir().join("current.json")
}

pub fn load_meta() -> Option<Meta> {
    serde_json::from_slice(&std::fs::read(meta_path()).ok()?).ok()
}

fn curl(url: &str, out: &Path) -> Result<(), String> {
    let status = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "--max-time", "120", "-o"])
        .arg(out)
        .arg(url)
        .status()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("curl failed for {url}: {status}"))
    }
}

fn is_nature(m: &Meta) -> bool {
    let text = format!("{} {}", m.title, m.copyright).to_lowercase();
    NATURE.iter().any(|w| text.contains(w))
}

/// `--update-wallpaper`: refresh the cached image of the day.
pub fn update() -> Result<(), String> {
    let dir = dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let archive_file = dir.join("archive.json.part");
    curl(ARCHIVE_URL, &archive_file)?;
    let archive: Archive = serde_json::from_slice(
        &std::fs::read(&archive_file).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Bing archive: {e}"))?;
    let _ = std::fs::remove_file(&archive_file);

    let pick = archive
        .images
        .iter()
        .find(|m| is_nature(m))
        .or_else(|| archive.images.first())
        .ok_or("Bing archive has no images")?
        .clone();

    if load_meta().is_some_and(|m| m.urlbase == pick.urlbase) && image_path().is_file() {
        println!("wallpaper up to date: {}", pick.title);
        return Ok(());
    }

    let part = dir.join("current.jpg.part");
    curl(&format!("https://www.bing.com{}_UHD.jpg", pick.urlbase), &part)?;
    // the image first, then the metadata: the greeter watches current.json
    std::fs::rename(&part, image_path()).map_err(|e| e.to_string())?;
    let meta_part = dir.join("current.json.part");
    std::fs::write(&meta_part, serde_json::to_vec_pretty(&pick).unwrap()).map_err(|e| e.to_string())?;
    std::fs::rename(&meta_part, meta_path()).map_err(|e| e.to_string())?;
    println!("wallpaper updated: {} ({})", pick.title, pick.copyright);
    Ok(())
}

/// Read and decode the cached image off the main thread (a UHD JPEG takes
/// a while, longer on software rendering machines).
pub async fn load() -> Option<gdk::Texture> {
    let path = image_path();
    gio::spawn_blocking(move || {
        let bytes = std::fs::read(path).ok()?;
        gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
    })
    .await
    .ok()
    .flatten()
}

/// Call `changed` when a new image of the day has landed. `update` writes
/// the metadata last, so its arrival means both files are complete. Keep
/// the returned monitor alive for as long as it should watch.
pub fn watch(changed: impl Fn() + 'static) -> Option<gio::FileMonitor> {
    let monitor = gio::File::for_path(meta_path())
        .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        .ok()?;
    monitor.connect_changed(move |_, _, _, event| {
        if matches!(
            event,
            gio::FileMonitorEvent::ChangesDoneHint
                | gio::FileMonitorEvent::Created
                | gio::FileMonitorEvent::MovedIn
                | gio::FileMonitorEvent::Renamed
        ) {
            changed();
        }
    });
    Some(monitor)
}

/// Where an image of `tw` x `th` goes to "cover" `r` (fill it, centered,
/// cropping the overflow), `zoom`ed around the centre.
pub fn cover(tw: f32, th: f32, r: graphene::Rect, zoom: f32) -> graphene::Rect {
    let scale = (r.width() / tw).max(r.height() / th) * zoom;
    let (dw, dh) = (tw * scale, th * scale);
    graphene::Rect::new(r.x() + (r.width() - dw) / 2.0, r.y() + (r.height() - dh) / 2.0, dw, dh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn meta(title: &str, copyright: &str, urlbase: &str) -> Meta {
        Meta { urlbase: urlbase.into(), title: title.into(), copyright: copyright.into(), startdate: "20261209".into() }
    }

    #[test]
    fn cover_fills_and_centres() {
        // a 2:1 image into a 1:1 square: height fits, sides cropped
        let r = cover(200.0, 100.0, graphene::Rect::new(10.0, 20.0, 100.0, 100.0), 1.0);
        assert_eq!((r.x(), r.y(), r.width(), r.height()), (-40.0, 20.0, 200.0, 100.0));
        // zoom grows around the centre
        let z = cover(100.0, 100.0, graphene::Rect::new(0.0, 0.0, 100.0, 100.0), 2.0);
        assert_eq!((z.x(), z.y(), z.width()), (-50.0, -50.0, 200.0));
    }

    #[test]
    fn nature_words() {
        assert!(is_nature(&meta("Misty Forest", "", "")));
        assert!(is_nature(&meta("Somewhere", "Yosemite National Park (© someone)", "")));
        assert!(!is_nature(&meta("City skyline", "© photographer", "")));
    }

    /// `update()` against a fake curl that serves `archive` for the Bing
    /// archive and writes "IMG <url>" for an image (or fails, see `mode`).
    fn update_with(dir: &Path, archive: &str, mode: &str) -> Result<(), String> {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("archive.json"), archive).unwrap();
        let curl = bin.join("curl");
        std::fs::write(
            &curl,
            format!(
                "#!/bin/sh\nmode='{mode}'\nfor a; do out=$prev_o; [ \"$prev\" = -o ] && o=$a; prev=$a; done\n\
                 url=$a\ncase \"$url\" in\n\
                 *HPImageArchive*) [ \"$mode\" = noarchive ] && exit 22; cp '{}' \"$o\";;\n\
                 *) [ \"$mode\" = noimage ] && exit 22; echo \"IMG $url\" > \"$o\";;\nesac\n",
                dir.join("archive.json").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
        std::env::set_var("SPLASH_GREETER_WALLPAPER_DIR", dir.join("wp"));
        let r = update();
        std::env::set_var("PATH", path);
        r
    }

    #[test]
    fn update_picks_and_caches() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("splash-wp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wp = dir.join("wp");

        let archive = r#"{"images":[
            {"urlbase":"/th?id=City","title":"City lights","copyright":"© a","startdate":"1"},
            {"urlbase":"/th?id=Fjord","title":"A fjord","copyright":"© b","startdate":"2"}]}"#;
        // the nature photo wins over the newer city one
        update_with(&dir, archive, "").unwrap();
        assert_eq!(load_meta().unwrap().urlbase, "/th?id=Fjord");
        let img = std::fs::read_to_string(wp.join("current.jpg")).unwrap();
        assert_eq!(img.trim(), "IMG https://www.bing.com/th?id=Fjord_UHD.jpg");
        assert_eq!(image_path(), wp.join("current.jpg"));
        // the same image again: nothing downloaded
        update_with(&dir, archive, "noimage").unwrap();
        // no nature photo: the newest one
        update_with(&dir, r#"{"images":[{"urlbase":"/c","title":"City","copyright":"x","startdate":"1"}]}"#, "").unwrap();
        assert_eq!(load_meta().unwrap().urlbase, "/c");

        // failures
        assert!(update_with(&dir, r#"{"images":[]}"#, "").unwrap_err().contains("no images"));
        assert!(update_with(&dir, "not json", "").unwrap_err().contains("Bing archive"));
        assert!(update_with(&dir, archive, "noarchive").unwrap_err().contains("curl failed"));
        assert!(update_with(&dir, r#"{"images":[{"urlbase":"/n","title":"x","copyright":"y","startdate":"1"}]}"#, "noimage")
            .unwrap_err()
            .contains("curl failed"));
        // the directory cannot be created
        std::env::set_var("SPLASH_GREETER_WALLPAPER_DIR", "/proc/no/such/dir");
        assert!(update().is_err());
        // curl missing altogether
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", "/nonexistent");
        std::env::set_var("SPLASH_GREETER_WALLPAPER_DIR", &wp);
        assert!(update().unwrap_err().contains("cannot run curl"));
        std::env::set_var("PATH", path);
        std::env::remove_var("SPLASH_GREETER_WALLPAPER_DIR");
        assert_eq!(dir_path_default(), PathBuf::from(DEFAULT_DIR));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dir_path_default() -> PathBuf {
        super::dir()
    }
}
