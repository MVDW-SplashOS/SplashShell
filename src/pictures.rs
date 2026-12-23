//! The pictures of an icon or widget script (`c.image("cover.png", ..)`):
//! from the app's own two directories, read beside the main thread, kept
//! until the file changes.

use gtk::{cairo, gdk_pixbuf, gio, glib};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

const MAX_BYTES: u64 = 8 << 20;
/// Of the file; what is kept is at most MAX_KEPT.
const MAX_SIDE: i32 = 8192;
const MAX_KEPT: i32 = 1024;
const MAX_PICTURES: usize = 16;

pub struct Pictures {
    /// best first
    dirs: Vec<PathBuf>,
    known: RefCell<HashMap<String, Known>>,
    redraw: RefCell<Option<Rc<dyn Fn()>>>,
}

struct Known {
    file: (PathBuf, Stamp),
    /// the old one while a new one is being read
    picture: Option<cairo::ImageSurface>,
}

/// Is different when a file is: Flatpak gives all of them the same time.
pub type Stamp = (SystemTime, u64, u64);

pub fn stamp(m: &std::fs::Metadata) -> std::io::Result<Stamp> {
    Ok((m.modified()?, std::os::unix::fs::MetadataExt::ino(m), m.len()))
}

/// Premultiplied BGRA without padding, as cairo has it.
pub struct Pixels {
    pub width: i32,
    pub height: i32,
    pub data: Vec<u8>,
}

impl Pixels {
    pub fn surface(self) -> Option<cairo::ImageSurface> {
        cairo::ImageSurface::create_for_data(self.data, cairo::Format::ARgb32, self.width, self.height, self.width * 4).ok()
    }
}

impl Pictures {
    pub fn new(dirs: Vec<PathBuf>) -> Pictures {
        Pictures { dirs, known: RefCell::default(), redraw: RefCell::default() }
    }

    /// Run `f` when a picture has been read. Without this they are read at
    /// once, on the spot.
    pub fn connect_ready(&self, f: impl Fn() + 'static) {
        self.redraw.replace(Some(Rc::new(f)));
    }

    /// None when there is none, or not yet.
    pub fn get(self: &Rc<Self>, name: &str) -> Result<Option<cairo::ImageSurface>, String> {
        check(name)?;
        let file = self.dirs.iter().find_map(|d| file(d, name));
        let Some(file) = file else { return Ok(None) };
        let mut known = self.known.borrow_mut();
        let old = match known.get(name) {
            Some(k) if k.file == file => return Ok(k.picture.clone()),
            Some(k) => k.picture.clone(),
            None if known.len() >= MAX_PICTURES => return Err(format!("more than {MAX_PICTURES} pictures")),
            None => None,
        };
        let Some(redraw) = self.redraw.borrow().clone() else {
            let picture = read(&file.0).and_then(Pixels::surface);
            known.insert(name.into(), Known { file, picture: picture.clone() });
            return Ok(picture);
        };
        known.insert(name.into(), Known { file: file.clone(), picture: old.clone() });
        let (weak, name) = (Rc::downgrade(self), name.to_string());
        glib::spawn_future_local(async move {
            let path = file.0.clone();
            let pixels = gio::spawn_blocking(move || read(&path)).await.ok().flatten();
            let Some(this) = weak.upgrade() else { return };
            if let Some(k) = this.known.borrow_mut().get_mut(&name).filter(|k| k.file == file) {
                if pixels.is_none() {
                    eprintln!("splash-shell: live icon: {} is not a usable picture", file.0.display());
                }
                k.picture = pixels.and_then(Pixels::surface);
            }
            redraw();
        });
        Ok(old)
    }
}

fn check(name: &str) -> Result<(), String> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
        return Err(format!("\"{name}\" is not the name of a picture"));
    }
    Ok(())
}

/// No links: they could point at what is not the app's.
fn file(dir: &Path, name: &str) -> Option<(PathBuf, Stamp)> {
    let p = dir.join(name);
    let m = p.symlink_metadata().ok().filter(|m| m.is_file() && m.len() <= MAX_BYTES)?;
    Some((p, stamp(&m).ok()?))
}

/// Where the picture `name` in `dir` is.
pub fn find(dir: &Path, name: &str) -> Result<PathBuf, String> {
    check(name)?;
    file(dir, name).map(|(p, _)| p).ok_or(format!("there is no picture {name}"))
}

fn read(path: &Path) -> Option<Pixels> {
    let (_, w, h) = gdk_pixbuf::Pixbuf::file_info(path)?;
    if w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let p = match w.max(h) > MAX_KEPT {
        true => gdk_pixbuf::Pixbuf::from_file_at_scale(path, MAX_KEPT, MAX_KEPT, true),
        false => gdk_pixbuf::Pixbuf::from_file(path),
    };
    let p = p.ok()?;
    // photos say which side is up
    let p = p.apply_embedded_orientation().unwrap_or(p);
    let (w, h, n, stride) = (p.width() as usize, p.height() as usize, p.n_channels() as usize, p.rowstride() as usize);
    let bytes = p.read_pixel_bytes();
    let mut data = Vec::with_capacity(w * h * 4);
    for row in bytes.chunks(stride).take(h) {
        for px in row[..w * n].chunks_exact(n) {
            let a = if n == 4 { px[3] } else { 255 };
            let by = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
            data.extend([by(px[2]), by(px[1]), by(px[0]), a]);
        }
    }
    Some(Pixels { width: w as i32, height: h as i32, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_own() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("splash-pictures-{}", std::process::id()));
        let (data, shipped) = (dir.join("data"), dir.join("shipped"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&shipped).unwrap();
        let picture = |path: &Path, pixel: u32| {
            let p = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, 3, 2).unwrap();
            p.fill(pixel);
            p.savev(path, "png", &[]).unwrap();
        };
        picture(&shipped.join("a.png"), 0xff0000ff);
        picture(&dir.join("secret.png"), 0xffffffff);
        std::os::unix::fs::symlink(dir.join("secret.png"), data.join("link.png")).unwrap();
        std::fs::write(data.join("broken.png"), "x").unwrap();
        let pictures = Rc::new(Pictures::new(vec![data.clone(), shipped]));
        let pixel = |name: &str| {
            pictures.get(name).unwrap().map(|s| {
                let mut first = [0; 4];
                s.with_data(|d| first.copy_from_slice(&d[..4])).unwrap();
                first
            })
        };
        assert_eq!(pixel("a.png"), Some([0, 0, 255, 255]));
        // the app's own wins from the one it came with
        picture(&data.join("a.png"), 0x00ff0080);
        assert_eq!(pixel("a.png"), Some([0, 128, 0, 128]));
        assert_eq!(pixel("link.png"), None);
        assert_eq!(pixel("broken.png"), None);
        assert_eq!(pixel("none.png"), None);
        for bad in ["../secret.png", "/etc/passwd", ".hidden", ""] {
            assert!(pictures.get(bad).is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
