//! Small pictures of pictures and videos. What gdk-pixbuf does not read,
//! ffmpeg does; that takes longer, so it is kept where all desktops keep it
//! (freedesktop.org thumbnail specification). A video gets the edges of a
//! film, which are not in what is kept: other programs draw their own.
//! SplashFiles and SplashShell have the same file.

use gtk::{gdk_pixbuf::Pixbuf, gio, glib, prelude::*};
use std::ffi::OsStr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SIZE: i32 = 256;
const TIME: &str = "tEXt::Thumb::MTime";

/// Slow: for a thread. `time` is that of the file.
pub fn load(p: &Path, video: bool, time: i64) -> Option<Pixbuf> {
    let b = plain(p, video, time)?;
    Some(if video { film(&b).unwrap_or(b) } else { b })
}

fn plain(p: &Path, video: bool, time: i64) -> Option<Pixbuf> {
    if !video {
        if let Ok(b) = Pixbuf::from_file_at_scale(p, SIZE, SIZE, true) {
            // photos say which side is up
            return Some(b.apply_embedded_orientation().unwrap_or(b));
        }
    }
    let uri = gio::File::for_path(p).uri();
    let kept = place(&uri)?;
    if let Some(b) = Pixbuf::from_file(&kept).ok().filter(|b| b.option(TIME).is_some_and(|t| t == time.to_string())) {
        return Some(b);
    }
    let part = kept.with_extension(format!("{}.part", std::process::id()));
    let made = still(p, &part, video).then(|| Pixbuf::from_file(&part).ok()).flatten();
    if let Some(b) = &made {
        let saved = b.savev(&part, "png", &[(TIME, &time.to_string()), ("tEXt::Thumb::URI", &uri)]).is_ok()
            && std::fs::set_permissions(&part, PermissionsExt::from_mode(0o600)).is_ok()
            && std::fs::rename(&part, &kept).is_ok();
        if saved {
            return made;
        }
    }
    let _ = std::fs::remove_file(&part);
    made
}

/// A dark strip with holes at the left and the right, over the picture.
fn film(b: &Pixbuf) -> Option<Pixbuf> {
    let (w, h, n, stride) = (b.width() as usize, b.height() as usize, b.n_channels() as usize, b.rowstride() as usize);
    let strip = w.max(h) as f32 / 10.0;
    // as many as fit, so that top and bottom are alike
    let step = h as f32 / (h as f32 / (strip * 0.95)).round().max(1.0);
    let (half_w, half_h, round) = (strip * 0.27, step * 0.3, strip * 0.1);
    let mut data = b.read_pixel_bytes().to_vec();
    for y in 0..h {
        // from the middle of the nearest hole
        let dy = ((y as f32 + 0.5) % step - step / 2.0).abs();
        for x in 0..w {
            let edge = (x as f32 + 0.5).min(w as f32 - x as f32 - 0.5);
            let on_strip = (strip - edge + 0.5).clamp(0.0, 1.0);
            if on_strip == 0.0 {
                continue;
            }
            let (qx, qy) = ((edge - strip / 2.0).abs() - half_w + round, dy - half_h + round);
            let away = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - round;
            let color = 26.0 + (232.0 - 26.0) * (0.5 - away).clamp(0.0, 1.0);
            let px = &mut data[y * stride + x * n..][..n];
            px.iter_mut().take(3).for_each(|c| *c = (*c as f32 + (color - *c as f32) * on_strip).round() as u8);
            if n == 4 {
                px[3] = px[3].max((on_strip * 255.0) as u8);
            }
        }
    }
    Some(Pixbuf::from_bytes(&glib::Bytes::from_owned(data), b.colorspace(), b.has_alpha(), 8, w as i32, h as i32, stride as i32))
}

fn place(uri: &str) -> Option<PathBuf> {
    let dir = glib::user_cache_dir().join("thumbnails/large");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
    Some(dir.join(format!("{}.png", glib::compute_checksum_for_string(glib::ChecksumType::Md5, uri)?)))
}

/// Videos often begin black: from a little later, and not the darkest.
fn still(p: &Path, to: &Path, video: bool) -> bool {
    let scale = format!("{}scale={SIZE}:{SIZE}:force_original_aspect_ratio=decrease", if video { "thumbnail=24," } else { "" });
    let from = |start: &[&str]| {
        // files are not trusted to end, nor to stay on this computer
        let done = Command::new("timeout").args(["20", "ffmpeg", "-v", "error", "-nostdin", "-protocol_whitelist", "file"]).args(start).arg("-i").arg(p)
            .args(["-map", "0:v:0", "-frames:v", "1", "-vf", &scale, "-c:v", "png", "-f", "image2", "-update", "1", "-y"].map(OsStr::new)).arg(to)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        // past the end of a short one: no error, and no picture
        done.is_ok_and(|s| s.success()) && to.metadata().is_ok_and(|m| m.len() > 0)
    };
    // not "-ss 0": that skips all of an animated WebP
    video && from(&["-ss", "20"]) || from(&[])
}
