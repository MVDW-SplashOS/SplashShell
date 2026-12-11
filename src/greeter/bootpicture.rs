//! The boot screen's last picture, recreated pixel for pixel: the Splash
//! Boot Manager logo (25% of the screen height, centered, on black) and the
//! completed progress bar below it. The greeter's first frame is exactly
//! what splash-boot-screen left on the display, so the login screen can
//! fade in from it without any visible jump.
//!
//! Geometry, resampler and bar shading are ports of
//! SplashBootScreen/splash-boot-screen.c (which itself copies
//! SplashBootManager/splash-logo.c); keep them in sync.

use gtk::cairo;

const HDR_MAGIC: &[u8] = b"SPLASHLOGO2";
const HDR_SIZE: usize = 28;
pub const LOGO_PATH: &str = "/usr/share/splashos/boot-logo-static.raw";
const LOGO_PERCENT: u32 = 25;
const OUTLINE_GREY: f32 = 176.0;
const FILL_WHITE: f32 = 255.0;

/// A decoded SPLASHLOGO2 asset (its last frame), BGR24.
pub struct Logo {
    w: u32,
    h: u32,
    bgr: Vec<u8>,
}

impl Logo {
    pub fn load(path: &str) -> Option<Logo> {
        let data = std::fs::read(path).ok()?;
        if data.len() < HDR_SIZE || &data[..HDR_MAGIC.len()] != HDR_MAGIC {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        let (w, h, n) = (u32_at(12), u32_at(16), u32_at(20));
        let fsize = w as usize * h as usize * 3;
        if w == 0 || h == 0 || n == 0 || data.len() < HDR_SIZE + fsize * n as usize {
            return None;
        }
        let last = HDR_SIZE + fsize * (n as usize - 1);
        Some(Logo {
            w,
            h,
            bgr: data[last..last + fsize].to_vec(),
        })
    }
}

/// Where the logo and the bar sit on a screen of the given size (device
/// pixels). Identical to the boot screen's computation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub tw: u32,
    pub th: u32,
    pub xoff: u32,
    pub yoff: u32,
    pub bar: Bar,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    border: f32,
    inset: f32,
}

impl Geometry {
    pub fn new(logo_w: u32, logo_h: u32, xres: u32, yres: u32) -> Geometry {
        let mut th = yres * LOGO_PERCENT / 100;
        let mut tw = (logo_w as u64 * th as u64 / logo_h as u64) as u32;
        if tw == 0 || th == 0 || tw > xres {
            tw = xres;
            th = (logo_h as u64 * tw as u64 / logo_w as u64) as u32;
        }
        let xoff = xres.saturating_sub(tw) / 2;
        let yoff = yres.saturating_sub(th) / 2;
        let h = (th / 20).max(6);
        let w = tw * 3 / 4;
        let border = if h >= 16 { 2.0 } else { 1.0 };
        Geometry {
            tw,
            th,
            xoff,
            yoff,
            bar: Bar {
                x: xres.saturating_sub(w) / 2,
                y: yoff + th + th / 6,
                w,
                h,
                border,
                inset: 2.0 * border,
            },
        }
    }
}

/// Box/tent resampling spans, 16.16 fixed point (splash-logo.c).
struct Span {
    first: u32,
    weights: Vec<u64>,
}

fn spans(src: u32, dst: u32) -> Vec<Span> {
    (0..dst)
        .map(|d| {
            let lo = d as u64 * src as u64 * 65536 / dst as u64;
            let hi = (d as u64 + 1) * src as u64 * 65536 / dst as u64;
            let first = (lo >> 16) as u32;
            let last = (((hi + 65535) >> 16) as u32).min(src);
            let weights = (first..last)
                .map(|i| {
                    let s = (i as u64) << 16;
                    let e = s + 65536;
                    hi.min(e) - lo.max(s)
                })
                .collect();
            Span { first, weights }
        })
        .collect()
}

/// A cairo RGB24 surface (B, G, R, x bytes - the fbdev layout) of the given
/// size, filled by `paint(buffer, stride)`.
fn surface(w: u32, h: u32, paint: impl FnOnce(&mut [u8], usize)) -> cairo::ImageSurface {
    let mut s = cairo::ImageSurface::create(cairo::Format::Rgb24, w as i32, h as i32)
        .expect("cairo surface");
    let stride = s.stride() as usize;
    {
        let mut data = s.data().expect("surface data");
        paint(&mut data, stride);
    }
    s
}

/// The logo, resampled to its on-screen size.
pub fn logo_surface(logo: &Logo, g: &Geometry) -> cairo::ImageSurface {
    let xs = spans(logo.w, g.tw);
    let ys = spans(logo.h, g.th);
    surface(g.tw, g.th, |buf, stride| {
        for (y, spy) in ys.iter().enumerate() {
            for (x, spx) in xs.iter().enumerate() {
                let (mut sb, mut sg, mut sr, mut sum) = (0u64, 0u64, 0u64, 0u64);
                for (j, wy) in spy.weights.iter().enumerate() {
                    let row = (spy.first as usize + j) * logo.w as usize * 3;
                    for (i, wx) in spx.weights.iter().enumerate() {
                        let p = row + (spx.first as usize + i) * 3;
                        let w = wy * wx;
                        sb += w * logo.bgr[p] as u64;
                        sg += w * logo.bgr[p + 1] as u64;
                        sr += w * logo.bgr[p + 2] as u64;
                        sum += w;
                    }
                }
                let d = y * stride + x * 4;
                buf[d] = ((sb + sum / 2) / sum) as u8;
                buf[d + 1] = ((sg + sum / 2) / sum) as u8;
                buf[d + 2] = ((sr + sum / 2) / sum) as u8;
                buf[d + 3] = 0;
            }
        }
    })
}

fn sd_capsule(px: f32, py: f32, x0: f32, y0: f32, w: f32, h: f32) -> f32 {
    let r = h / 2.0;
    let cx = px.clamp(x0 + r, x0 + w - r);
    let (dx, dy) = (px - cx, py - (y0 + r));
    (dx * dx + dy * dy).sqrt() - r
}

fn coverage(sd: f32) -> f32 {
    (0.5 - sd).clamp(0.0, 1.0)
}

/// The completed progress bar (plus its 1px margin), positioned at
/// (bar.x - 1, bar.y - 1). Grey value per pixel; black is transparent
/// enough because it is drawn over black.
pub fn bar_surface(b: &Bar) -> cairo::ImageSurface {
    let (ox, oy, ow, oh) = (b.x as f32, b.y as f32, b.w as f32, b.h as f32);
    let (ix, iy) = (ox + b.inset, oy + b.inset);
    let (iw, ih) = (ow - 2.0 * b.inset, oh - 2.0 * b.inset);
    surface(b.w + 2, b.h + 2, |buf, stride| {
        for row in 0..b.h + 2 {
            for col in 0..b.w + 2 {
                let px = (b.x + col) as f32 - 1.0 + 0.5;
                let py = (b.y + row) as f32 - 1.0 + 0.5;
                let outer = coverage(sd_capsule(px, py, ox, oy, ow, oh));
                let hole = coverage(sd_capsule(
                    px,
                    py,
                    ox + b.border,
                    oy + b.border,
                    ow - 2.0 * b.border,
                    oh - 2.0 * b.border,
                ));
                let fill = coverage(sd_capsule(px, py, ix, iy, iw, ih));
                let v = (outer - hole) * OUTLINE_GREY + fill * FILL_WHITE;
                let c = (v + 0.5).clamp(0.0, 255.0) as u8;
                let d = row as usize * stride + col as usize * 4;
                buf[d] = c;
                buf[d + 1] = c;
                buf[d + 2] = c;
                buf[d + 3] = 0;
            }
        }
    })
}

/// Everything needed to paint the boot picture on one screen size.
pub struct Picture {
    pub geometry: Geometry,
    pub logo: cairo::ImageSurface,
    pub bar: cairo::ImageSurface,
}

impl Picture {
    pub fn new(logo: &Logo, xres: u32, yres: u32) -> Picture {
        let geometry = Geometry::new(logo.w, logo.h, xres, yres);
        Picture {
            logo: logo_surface(logo, &geometry),
            bar: bar_surface(&geometry.bar),
            geometry,
        }
    }

    /// Paint on a black screen: the logo, and the bar at `bar_alpha`.
    pub fn draw(&self, cr: &cairo::Context, bar_alpha: f64) {
        let g = &self.geometry;
        let _ = cr.set_source_surface(&self.logo, g.xoff as f64, g.yoff as f64);
        let _ = cr.paint();
        if bar_alpha > 0.0 {
            let _ = cr.set_source_surface(&self.bar, g.bar.x as f64 - 1.0, g.bar.y as f64 - 1.0);
            // The bar surface is opaque grey-on-black; drawn with alpha over
            // the black background it fades exactly like the boot screen.
            let _ = cr.paint_with_alpha(bar_alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(w: u32, h: u32, frames: u32, len: Option<usize>) -> std::path::PathBuf {
        let mut d = HDR_MAGIC.to_vec();
        d.resize(HDR_SIZE, 0);
        d[12..16].copy_from_slice(&w.to_le_bytes());
        d[16..20].copy_from_slice(&h.to_le_bytes());
        d[20..24].copy_from_slice(&frames.to_le_bytes());
        for f in 0..frames {
            d.extend(std::iter::repeat_n(f as u8 + 1, (w * h * 3) as usize));
        }
        d.truncate(len.unwrap_or(d.len()));
        let p = std::env::temp_dir().join(format!("splash-logo-{w}x{h}x{frames}-{len:?}-{}", std::process::id()));
        std::fs::write(&p, d).unwrap();
        p
    }

    #[test]
    fn logo_loading() {
        let load = |p: std::path::PathBuf| {
            let l = Logo::load(p.to_str().unwrap());
            let _ = std::fs::remove_file(p);
            l
        };
        // the last frame of a valid asset
        let logo = load(asset(4, 2, 3, None)).unwrap();
        assert_eq!((logo.w, logo.h), (4, 2));
        assert!(logo.bgr.iter().all(|&b| b == 3));
        assert!(Logo::load("/nonexistent").is_none());
        assert!(load(asset(4, 2, 1, Some(10))).is_none(), "shorter than the header");
        assert!(load(asset(0, 2, 1, None)).is_none(), "zero width");
        assert!(load(asset(4, 2, 0, None)).is_none(), "no frames");
        assert!(load(asset(4, 2, 2, Some(HDR_SIZE + 30))).is_none(), "truncated frames");
        let p = std::env::temp_dir().join(format!("splash-logo-badmagic-{}", std::process::id()));
        std::fs::write(&p, vec![b'X'; HDR_SIZE + 64]).unwrap();
        assert!(load(p).is_none(), "wrong magic");
    }

    #[test]
    fn geometry_on_odd_screens() {
        // a very wide logo on a narrow screen: fit the width instead
        let g = Geometry::new(4000, 100, 640, 480);
        assert_eq!(g.tw, 640);
        assert!(g.th < 100);
        // a picture renders with and without the bar
        let logo = Logo { w: 8, h: 4, bgr: vec![200; 8 * 4 * 3] };
        let pic = Picture::new(&logo, 320, 200);
        let s = cairo::ImageSurface::create(cairo::Format::Rgb24, 320, 200).unwrap();
        let cr = cairo::Context::new(&s).unwrap();
        pic.draw(&cr, 0.0);
        pic.draw(&cr, 1.0);
    }

    /// The greeter's first frame must equal the boot screen's last one.
    /// SPLASH_TEST_LOGO: a SPLASHLOGO2 asset; SPLASH_TEST_REF_<W>x<H>: a
    /// raw 32bpp dump from `splash-boot-screen` (SPLASH_TEST_PROGRESS=1).
    #[test]
    fn matches_boot_screen() {
        let Ok(logo_path) = std::env::var("SPLASH_TEST_LOGO") else {
            eprintln!("SPLASH_TEST_LOGO not set, skipping");
            return;
        };
        let logo = Logo::load(&logo_path).expect("logo");
        for (w, h) in [(1280u32, 800u32), (1920, 1080), (1024, 768)] {
            let Ok(reference) = std::env::var(format!("SPLASH_TEST_REF_{w}x{h}")) else {
                continue;
            };
            let reference = std::fs::read(reference).unwrap();
            let pic = Picture::new(&logo, w, h);
            let mut screen = cairo::ImageSurface::create(cairo::Format::Rgb24, w as i32, h as i32).unwrap();
            {
                let cr = cairo::Context::new(&screen).unwrap();
                cr.set_source_rgb(0.0, 0.0, 0.0);
                cr.paint().unwrap();
                pic.draw(&cr, 1.0);
            }
            screen.flush();
            let stride = screen.stride() as usize;
            let data = screen.data().unwrap();
            let mut diff = 0usize;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let a = &data[y * stride + x * 4..y * stride + x * 4 + 3];
                    let b = &reference[(y * w as usize + x) * 4..(y * w as usize + x) * 4 + 3];
                    if a != b {
                        diff += 1;
                    }
                }
            }
            assert_eq!(diff, 0, "{w}x{h}: {diff} pixels differ from the boot screen");
            eprintln!("{w}x{h}: identical to the boot screen");
        }
    }
}
