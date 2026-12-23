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
///
/// The user's own picture (Settings › Appearance) comes first; when it is gone
/// (a USB stick), the image of the day is there again.
pub async fn load() -> Option<gdk::Texture> {
    let own = own_picture();
    let path = image_path();
    gio::spawn_blocking(move || {
        if let Some(t) = own.and_then(|p| read(&p)) {
            return Some(t);
        }
        let bytes = std::fs::read(path).ok()?;
        gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
    })
    .await
    .ok()
    .flatten()
}

/// GNOME's keys for the background.
pub fn background() -> Option<gio::Settings> {
    let schema = gio::SettingsSchemaSource::default()?.lookup("org.gnome.desktop.background", true)?;
    Some(gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

/// Only what somebody chose: the default is a picture of GNOME.
fn own_picture() -> Option<PathBuf> {
    let uri = background()?.user_value("picture-uri")?.get::<String>()?;
    gio::File::for_uri(&uri).path().filter(|p| p.is_file())
}

/// Any picture there is a loader for, not bigger than a screen needs.
fn read(path: &Path) -> Option<gdk::Texture> {
    const MOST: i32 = 5120;
    let (_, w, h) = gtk::gdk_pixbuf::Pixbuf::file_info(path)?;
    let p = if w > MOST || h > MOST { gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, MOST, MOST, true) } else { gtk::gdk_pixbuf::Pixbuf::from_file(path) };
    let p = p.ok()?.apply_embedded_orientation()?;
    let format = if p.has_alpha() { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
    Some(gdk::MemoryTexture::new(p.width(), p.height(), format, &p.read_pixel_bytes(), p.rowstride() as usize).upcast())
}

/// Width of the blurred wallpaper. It is only ever seen blurred and
/// stretched over the screen, so a small image is enough (and quick to
/// blur and upload).
const BLUR_WIDTH: usize = 480;
/// Box blur radius at BLUR_WIDTH (three passes: about a Gaussian), ~25px
/// on a 1280px screen - GNOME's "Blur my Shell" overview look.
const BLUR_RADIUS: usize = 9;
/// Colour boost after blurring (blurring washes colours out; macOS'
/// "vibrancy" saturates them).
const BLUR_SATURATION: f32 = 1.25;

/// The overview's frosted backdrop: `texture` scaled down, blurred and
/// saturated. Runs off the main thread.
pub async fn blurred(texture: gdk::Texture) -> Option<gdk::Texture> {
    gio::spawn_blocking(move || {
        let (w, h) = (texture.width() as usize, texture.height() as usize);
        if w == 0 || h == 0 {
            return None;
        }
        let stride = w * 4;
        let mut pixels = vec![0u8; stride * h];
        // GdkMemoryFormat default: premultiplied B8G8R8A8 (byte order)
        texture.download(&mut pixels, stride);
        let (bw, bh, mut small) = downscale(&pixels, w, h, BLUR_WIDTH);
        for _ in 0..3 {
            box_blur(&mut small, bw, bh, BLUR_RADIUS);
        }
        saturate(&mut small, BLUR_SATURATION);
        let bytes = glib::Bytes::from_owned(small);
        Some(
            gdk::MemoryTexture::new(bw as i32, bh as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, bw * 4)
                .upcast::<gdk::Texture>(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Area-average `pixels` (w x h, 4 bytes each) down to `target_w` wide
/// (never up). Returns (width, height, pixels).
pub fn downscale(pixels: &[u8], w: usize, h: usize, target_w: usize) -> (usize, usize, Vec<u8>) {
    let tw = target_w.clamp(1, w);
    let th = ((h * tw) as f64 / w as f64).round().max(1.0) as usize;
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1));
            let mut acc = [0u32; 4];
            for y in y0..y1 {
                let row = &pixels[(y * w + x0) * 4..(y * w + x1) * 4];
                for px in row.chunks_exact(4) {
                    for c in 0..4 {
                        acc[c] += px[c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (ty * tw + tx) * 4;
            for c in 0..4 {
                out[o + c] = ((acc[c] + n / 2) / n) as u8;
            }
        }
    }
    (tw, th, out)
}

/// One horizontal and one vertical box blur pass of `radius`, edges
/// clamped (so the borders do not darken).
pub fn box_blur(pixels: &mut [u8], w: usize, h: usize, radius: usize) {
    let mut line: Vec<[u32; 4]> = Vec::new();
    let pass = |pixels: &mut [u8], len: usize, count: usize, index: &dyn Fn(usize, usize) -> usize,
                line: &mut Vec<[u32; 4]>| {
        let r = radius as isize;
        let n = (2 * radius + 1) as u32;
        for k in 0..count {
            line.clear();
            line.extend((0..len).map(|i| {
                let o = index(k, i);
                [pixels[o] as u32, pixels[o + 1] as u32, pixels[o + 2] as u32, pixels[o + 3] as u32]
            }));
            let at = |i: isize| line[i.clamp(0, len as isize - 1) as usize];
            let mut sum = [0u32; 4];
            for i in -r..=r {
                let p = at(i);
                for c in 0..4 {
                    sum[c] += p[c];
                }
            }
            for i in 0..len {
                let o = index(k, i);
                for c in 0..4 {
                    pixels[o + c] = ((sum[c] + n / 2) / n) as u8;
                }
                let (add, sub) = (at(i as isize + r + 1), at(i as isize - r));
                for c in 0..4 {
                    sum[c] = sum[c] + add[c] - sub[c];
                }
            }
        }
    };
    pass(pixels, w, h, &|row, i| (row * w + i) * 4, &mut line);
    pass(pixels, h, w, &|col, i| (i * w + col) * 4, &mut line);
}

/// Scale the colours' saturation by `amount` (B, G, R, A bytes).
pub fn saturate(pixels: &mut [u8], amount: f32) {
    for px in pixels.chunks_exact_mut(4) {
        let (b, g, r) = (px[0] as f32, px[1] as f32, px[2] as f32);
        let grey = 0.0721 * b + 0.7154 * g + 0.2125 * r;
        let a = px[3] as f32;
        for c in 0..3 {
            px[c] = (grey + (px[c] as f32 - grey) * amount).clamp(0.0, a) as u8;
        }
    }
}

/// Where the shell hands the blurred wallpaper to the splash-overview
/// plugin.
pub fn backdrop_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    dir.join("splash-shell-backdrop.png")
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
    fn blur_steps() {
        // a 4x2 image: left half white, right half black (opaque)
        let mut px = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 255 } else { 0 };
                px.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (w, h, small) = downscale(&px, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&small, &[255, 255, 255, 255, 0, 0, 0, 255]);
        // never upscales
        assert_eq!(downscale(&px, 4, 2, 100).0, 4);
        // a blur spreads the edge but keeps flat areas and alpha
        let mut row = px[..16].to_vec();
        box_blur(&mut row, 4, 1, 1);
        assert_eq!(row[0], 255, "clamped edge stays white");
        assert!(row[4] > 128 && row[4] < 255);
        assert!(row[8] > 0 && row[8] < 128);
        assert!(row.chunks(4).all(|p| p[3] == 255));
        // saturation: grey stays grey, colours move away from it
        let mut grey = vec![100, 100, 100, 255];
        saturate(&mut grey, 1.5);
        assert_eq!(grey, [100, 100, 100, 255]);
        let mut red = vec![50, 50, 200, 255];
        saturate(&mut red, 1.5);
        assert!(red[2] > 200 && red[0] < 50);
        // premultiplied: never above alpha
        let mut half = vec![0, 0, 120, 128];
        saturate(&mut half, 3.0);
        assert!(half[2] <= 128);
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
