//! What is drawn on a screenshot before it is taken: a pen, a highlighter,
//! arrows, boxes, numbers, and black bars or blocks over what nobody should see. The same drawing
//! goes over the still screen (screenshot.rs) and into the picture.
//!
//! A block looks like pixels made large, but it is not: those, and a blur,
//! can be undone for text. It has the one average colour of what it covers,
//! lighter and darker by chance. A bar does not even tell that colour.

use gtk::cairo::{self, Context, LineCap, LineJoin};
use gtk::gdk;
use gtk::prelude::*;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Tool {
    #[default]
    Bar,
    Blocks,
    Pen,
    Highlighter,
    Arrow,
    Box,
    Number,
}

pub type Color = (f64, f64, f64);
/// Red first; the names are for the buttons and style.css.
pub const COLORS: [(&str, Color); 5] = [
    ("Red", (0.93, 0.20, 0.23)),
    ("Yellow", (0.98, 0.80, 0.18)),
    ("Green", (0.20, 0.78, 0.35)),
    ("Blue", (0.21, 0.52, 0.89)),
    ("White", (1.0, 1.0, 1.0)),
];

/// One of the squares of a block.
const SQUARE: f64 = 12.0;
/// Shorter than this was a click.
const LEAST: f64 = 4.0;

type Point = (f64, f64);

/// In the pixels of a window, or in those of a screen as they are counted
/// on it; `size` is how large a pixel on the screen is there.
#[derive(Clone, Debug)]
pub struct Mark {
    pub tool: Tool,
    pub color: Color,
    pub size: f64,
    /// what a number says
    pub number: usize,
    points: Vec<Point>,
}

impl Mark {
    pub fn new(tool: Tool, color: Color, size: f64, at: Point) -> Mark {
        Mark { tool, color, size, number: 1, points: vec![at] }
    }

    /// The pointer is here now.
    pub fn pull(&mut self, to: Point) {
        match self.tool {
            Tool::Pen | Tool::Highlighter => {
                if self.points.last() != Some(&to) {
                    self.points.push(to);
                }
            }
            // it is taken along
            Tool::Number => self.points = vec![to],
            _ => {
                self.points.truncate(1);
                self.points.push(to);
            }
        }
    }

    /// Something can be seen of it: a pen leaves a dot too, and a number needs a click.
    pub fn counts(&self) -> bool {
        let (_, _, w, h) = self.corners();
        matches!(self.tool, Tool::Pen | Tool::Highlighter | Tool::Number) || w.max(h) >= LEAST * self.size
    }

    fn corners(&self) -> (f64, f64, f64, f64) {
        let fold = |f: fn(f64, f64) -> f64, by: fn(&Point) -> f64| self.points.iter().map(by).reduce(f).unwrap_or(0.0);
        let (x, y) = (fold(f64::min, |p| p.0), fold(f64::min, |p| p.1));
        (x, y, fold(f64::max, |p| p.0) - x, fold(f64::max, |p| p.1) - y)
    }

    /// x, y, width, height: what it covers, to whole pixels.
    pub fn covers(&self) -> (f64, f64, f64, f64) {
        let (x, y, w, h) = self.corners();
        let (l, t) = (x.floor(), y.floor());
        (l, t, (x + w).ceil() - l, (y + h).ceil() - t)
    }

    /// All that is painted.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        let (x, y, w, h) = self.covers();
        let more = 24.0 * self.size;
        (x - more, y - more, w + 2.0 * more, h + 2.0 * more)
    }

    pub fn draw(&self, cr: &Context) -> Result<(), cairo::Error> {
        let (r, g, b) = self.color;
        let (first, last) = (self.points[0], *self.points.last().expect("never empty"));
        cr.save()?;
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        cr.set_source_rgb(r, g, b);
        match self.tool {
            Tool::Pen | Tool::Highlighter => {
                let pen = self.tool == Tool::Pen;
                cr.set_line_width(if pen { 5.0 } else { 20.0 } * self.size);
                if !pen {
                    cr.set_source_rgba(r, g, b, 0.45);
                }
                // round through the middle of each step
                cr.move_to(first.0, first.1);
                for p in self.points.windows(2) {
                    let (x, y) = cr.current_point()?;
                    let (a, m) = (p[0], ((p[0].0 + p[1].0) / 2.0, (p[0].1 + p[1].1) / 2.0));
                    let near = |from: f64, to: f64| from + (to - from) * 2.0 / 3.0;
                    cr.curve_to(near(x, a.0), near(y, a.1), near(m.0, a.0), near(m.1, a.1), m.0, m.1);
                }
                cr.line_to(last.0, last.1);
                cr.stroke()?;
            }
            Tool::Arrow => {
                cr.set_line_width(5.0 * self.size);
                let (dx, dy) = (last.0 - first.0, last.1 - first.1);
                let (way, long) = (dy.atan2(dx), dx.hypot(dy));
                let head = (20.0 * self.size).min(long * 0.6);
                cr.move_to(first.0, first.1);
                cr.line_to(last.0, last.1);
                for side in [-1.0, 1.0] {
                    let a = way + PI + side * PI / 5.5;
                    cr.move_to(last.0, last.1);
                    cr.line_to(last.0 + head * a.cos(), last.1 + head * a.sin());
                }
                cr.stroke()?;
            }
            Tool::Box => {
                cr.set_line_width(4.0 * self.size);
                let (x, y, w, h) = self.corners();
                let round = (6.0 * self.size).min(w / 2.0).min(h / 2.0);
                rounded(cr, (x, y, w, h), round);
                cr.stroke()?;
            }
            Tool::Number => {
                // dark on the light colours
                let on = if 0.3 * r + 0.59 * g + 0.11 * b > 0.65 { 0.1 } else { 1.0 };
                cr.arc(first.0, first.1, 14.0 * self.size, 0.0, TAU);
                cr.fill_preserve()?;
                cr.set_source_rgb(on, on, on);
                cr.set_line_width(2.0 * self.size);
                cr.stroke()?;
                let text = self.number.to_string();
                figures(cr, &text, first, [17.0, 15.0, 11.0][text.len().min(3) - 1] * self.size)?;
            }
            Tool::Bar => {
                cr.set_antialias(cairo::Antialias::None);
                cr.set_source_rgb(0.0, 0.0, 0.0);
                let (x, y, w, h) = self.covers();
                cr.rectangle(x, y, w, h);
                cr.fill()?;
            }
            Tool::Blocks => {
                // no soft edge: something would be left there
                cr.set_antialias(cairo::Antialias::None);
                let (x, y, w, h) = self.covers();
                cr.rectangle(x, y, w, h);
                cr.clip();
                cr.paint()?;
                let square = SQUARE * self.size;
                for j in 0..(h / square).ceil() as u32 {
                    for i in 0..(w / square).ceil() as u32 {
                        let light = 0.80 + 0.40 * chance(i, j);
                        cr.set_source_rgb((r * light).min(1.0), (g * light).min(1.0), (b * light).min(1.0));
                        cr.rectangle(x + i as f64 * square, y + j as f64 * square, square, square);
                        cr.fill()?;
                    }
                }
            }
        }
        cr.restore()
    }
}

/// 0 to 1, by where it is and nothing else.
fn chance(i: u32, j: u32) -> f64 {
    let mut n = i.wrapping_mul(0x9E37_79B1) ^ j.wrapping_mul(0x85EB_CA77);
    n = (n ^ (n >> 15)).wrapping_mul(0x2C1B_3C6D);
    n = (n ^ (n >> 12)).wrapping_mul(0x297A_2D39);
    f64::from((n ^ (n >> 15)) & 0xFFFF) / 65535.0
}

/// Bold, with the middle at a point.
fn figures(cr: &Context, text: &str, (x, y): Point, large: f64) -> Result<(), cairo::Error> {
    cr.select_font_face("sans-serif", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(large);
    let e = cr.text_extents(text)?;
    cr.move_to(x - e.x_bearing() - e.width() / 2.0, y - e.y_bearing() - e.height() / 2.0);
    cr.show_text(text)?;
    // it ends behind the text, and a line would go on from there
    cr.new_path();
    Ok(())
}

pub fn rounded(cr: &Context, (x, y, w, h): (f64, f64, f64, f64), r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
    cr.close_path();
}

/// The pixels of a picture: blue, green, red, alpha.
pub struct Pixels {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Pixels {
    pub fn of(t: &gdk::Texture) -> Pixels {
        let (width, height) = (t.width() as usize, t.height() as usize);
        let mut data = vec![0; width * height * 4];
        t.download(&mut data, width * 4);
        Pixels { width, height, data }
    }

    /// The average of a part, `scale` pixels to one of the part's.
    pub fn average(&self, (x, y, w, h): (f64, f64, f64, f64), scale: f64) -> Color {
        let range = |from: f64, long: f64, most: usize| {
            let a = ((from * scale).max(0.0) as usize).min(most - 1);
            let b = (((from + long) * scale).max(0.0) as usize).clamp(a + 1, most);
            (a..b).step_by(((b - a) / 64).max(1))
        };
        let (mut sum, mut n) = ([0u64; 3], 0u64);
        for y in range(y, h, self.height) {
            for x in range(x, w, self.width) {
                let p = &self.data[(y * self.width + x) * 4..];
                (0..3).for_each(|c| sum[c] += u64::from(p[c]));
                n += 1;
            }
        }
        let part = |c: usize| sum[c] as f64 / (n.max(1) * 255) as f64;
        (part(2), part(1), part(0))
    }
}

/// The picture with the marks in it, `scale` pixels to one of theirs.
pub fn apply(picture: &gdk::Texture, marks: &[Mark], scale: f64) -> Option<gdk::Texture> {
    let Pixels { width, height, data } = Pixels::of(picture);
    let stride = width as i32 * 4;
    let mut all = cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, width as i32, height as i32, stride).ok()?;
    {
        let cr = Context::new(&all).ok()?;
        cr.scale(scale, scale);
        for m in marks {
            // a window has round corners: nothing beside it
            cr.push_group();
            m.draw(&cr).ok()?;
            cr.pop_group_to_source().ok()?;
            cr.set_operator(cairo::Operator::Atop);
            cr.paint().ok()?;
            cr.set_operator(cairo::Operator::Over);
        }
    }
    all.flush();
    let data = all.data().ok()?;
    let bytes = gtk::glib::Bytes::from(&*data);
    Some(gdk::MemoryTexture::new(width as i32, height as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride as usize).upcast())
}

/// The icon of a tool, 16 large.
pub fn icon(cr: &Context, tool: Tool) -> Result<(), cairo::Error> {
    cr.set_line_width(2.0);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);
    match tool {
        // a bar between lines of text
        Tool::Bar => {
            cr.set_line_width(1.5);
            for y in [2.0, 14.0] {
                cr.move_to(2.0, y);
                cr.line_to(14.0, y);
            }
            cr.stroke()?;
            rounded(cr, (0.5, 5.0, 15.0, 6.0), 1.0);
            cr.fill()
        }
        // some squares of it
        Tool::Blocks => {
            for (i, j) in [(0, 0), (2, 0), (1, 1), (3, 1), (0, 2), (2, 2), (1, 3), (3, 3)] {
                cr.rectangle(1.0 + 3.5 * i as f64, 1.0 + 3.5 * j as f64, 3.5, 3.5);
            }
            cr.fill()
        }
        Tool::Pen => {
            cr.move_to(1.5, 12.0);
            cr.curve_to(4.0, 2.0, 7.0, 2.0, 7.5, 7.0);
            cr.curve_to(8.0, 13.0, 11.0, 13.0, 14.5, 4.0);
            cr.stroke()
        }
        Tool::Highlighter => {
            cr.set_line_width(1.5);
            cr.move_to(1.5, 14.5);
            cr.line_to(14.5, 14.5);
            cr.stroke()?;
            cr.move_to(4.5, 11.0);
            cr.line_to(4.5, 8.0);
            cr.line_to(11.0, 1.5);
            cr.line_to(14.0, 4.5);
            cr.line_to(7.5, 11.0);
            cr.close_path();
            cr.fill()
        }
        Tool::Arrow => {
            cr.move_to(2.5, 13.5);
            cr.line_to(13.0, 3.0);
            cr.move_to(6.0, 2.8);
            cr.line_to(13.2, 2.8);
            cr.line_to(13.2, 10.0);
            cr.stroke()
        }
        Tool::Box => {
            rounded(cr, (2.0, 3.0, 12.0, 10.0), 2.5);
            cr.stroke()
        }
        Tool::Number => {
            cr.set_line_width(1.5);
            cr.arc(8.0, 8.0, 6.75, 0.0, TAU);
            cr.stroke()?;
            figures(cr, "1", (8.0, 8.0), 10.0)
        }
    }
}

/// A round colour to choose, 18 large.
pub fn swatch(cr: &Context, (r, g, b): Color) -> Result<(), cairo::Error> {
    cr.arc(9.0, 9.0, 7.0, 0.0, TAU);
    cr.set_source_rgb(r, g, b);
    cr.fill()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: usize, h: usize, at: impl Fn(usize, usize) -> [u8; 4]) -> gdk::Texture {
        let data: Vec<u8> = (0..w * h).flat_map(|i| at(i % w, i / w)).collect();
        gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &gtk::glib::Bytes::from_owned(data), w * 4).upcast()
    }

    fn mark(tool: Tool, color: Color, from: Point, to: Point) -> Mark {
        let mut m = Mark::new(tool, color, 1.0, from);
        m.pull(to);
        m
    }

    /// Two texts of the same darkness give the same block, to the last pixel.
    #[test]
    fn nothing_is_left_under_a_block() {
        let secret = |n: usize| picture(120, 80, move |x, y| if (x / 2 + y / 3 + n) % 2 == 0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] });
        let hide = |t: &gdk::Texture| {
            let mut m = mark(Tool::Blocks, (0.0, 0.0, 0.0), (10.3, 9.6), (69.5, 49.2));
            m.color = (0.5, 0.5, 0.5);
            Pixels::of(&apply(t, &[m], 1.5).unwrap())
        };
        let (a, b) = (hide(&secret(0)), hide(&secret(1)));
        let covered = |x: usize, y: usize| x >= 15 && y >= 14 && x < 105 && y < 75;
        for y in 0..80 {
            for x in 0..120 {
                let i = (y * 120 + x) * 4;
                if covered(x, y) {
                    assert_eq!(a.data[i..i + 4], b.data[i..i + 4], "{x},{y}");
                } else if !(13..=106).contains(&x) || !(12..=76).contains(&y) {
                    assert_ne!(a.data[i], b.data[i], "{x},{y}");
                }
            }
        }
    }

    /// Black to the last pixel, whatever colour is chosen, and nothing beside it.
    #[test]
    fn a_bar_is_black() {
        let text = picture(120, 80, |x, y| if (x / 2 + y / 3) % 2 == 0 { [40, 60, 80, 255] } else { [255, 255, 255, 255] });
        let bar = mark(Tool::Bar, COLORS[0].1, (10.3, 9.6), (69.5, 49.2));
        let (was, is) = (Pixels::of(&text), Pixels::of(&apply(&text, &[bar], 1.5).unwrap()));
        for y in 0..80 {
            for x in 0..120 {
                let i = (y * 120 + x) * 4;
                if (15..105).contains(&x) && (14..75).contains(&y) {
                    assert_eq!(is.data[i..i + 4], [0, 0, 0, 255], "{x},{y}");
                } else if !(13..=106).contains(&x) || !(12..=76).contains(&y) {
                    assert_eq!(is.data[i..i + 4], was.data[i..i + 4], "{x},{y}");
                }
            }
        }
    }

    #[test]
    fn averages() {
        let half = Pixels::of(&picture(10, 4, |x, _| if x < 5 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }));
        assert_eq!(half.average((0.0, 0.0, 5.0, 4.0), 1.0), (0.0, 0.0, 1.0));
        assert_eq!(half.average((0.0, 0.0, 5.0, 2.0), 2.0), (0.5, 0.0, 0.5));
        // beside the picture
        assert_eq!(half.average((50.0, -9.0, 5.0, 2.0), 1.0), (1.0, 0.0, 0.0));
    }

    #[test]
    fn marks_are_where_they_were_drawn() {
        let red = COLORS[0].1;
        let white = picture(100, 100, |_, _| [255, 255, 255, 255]);
        for tool in [Tool::Pen, Tool::Highlighter, Tool::Arrow, Tool::Box] {
            let p = Pixels::of(&apply(&white, &[mark(tool, red, (10.0, 10.0), (40.0, 40.0))], 2.0).unwrap());
            let at = |x: usize, y: usize| p.data[(y * 100 + x) * 4 + 1];
            // green is taken away where it is red
            let on = if tool == Tool::Box { at(50, 20) } else { at(50, 50) };
            assert!(on < 180, "{tool:?} {on}");
            assert_eq!((at(95, 5), at(5, 95)), (255, 255), "{tool:?}");
        }
        // not beside a window
        let nothing = picture(20, 20, |_, _| [0; 4]);
        let p = Pixels::of(&apply(&nothing, &[mark(Tool::Box, red, (2.0, 2.0), (18.0, 18.0))], 1.0).unwrap());
        assert!(p.data.iter().all(|b| *b == 0));
    }

    #[test]
    fn a_number_is_where_it_was_let_go() {
        let white = picture(100, 100, |_, _| [255, 255, 255, 255]);
        let with = |n: usize| {
            let mut m = mark(Tool::Number, COLORS[0].1, (20.0, 20.0), (60.0, 60.0));
            m.number = n;
            assert!(m.counts());
            Pixels::of(&apply(&white, &[m], 1.0).unwrap()).data
        };
        let (one, two) = (with(1), with(2));
        let green = |x: usize, y: usize| one[(y * 100 + x) * 4 + 1];
        assert!(green(60, 49) < 100 && green(20, 20) == 255 && green(60, 80) == 255);
        assert_ne!(one, two);
        // no line from one to the next
        let two = [(20.0, 20.0), (80.0, 80.0)].map(|at| mark(Tool::Number, COLORS[0].1, at, at));
        let both = Pixels::of(&apply(&picture(100, 100, |_, _| [0, 0, 0, 255]), &two, 1.0).unwrap()).data;
        for y in 40..60 {
            assert!(both[y * 400..(y + 1) * 400].chunks(4).all(|p| p == [0, 0, 0, 255]), "{y}");
        }
    }

    #[test]
    fn a_click_is_no_box() {
        assert!(!mark(Tool::Box, (0.0, 0.0, 0.0), (5.0, 5.0), (7.0, 6.0)).counts());
        assert!(mark(Tool::Blocks, (0.0, 0.0, 0.0), (5.0, 5.0), (50.0, 6.0)).counts());
        assert!(Mark::new(Tool::Pen, (0.0, 0.0, 0.0), 1.0, (5.0, 5.0)).counts());
        let m = mark(Tool::Blocks, (0.0, 0.0, 0.0), (5.6, 5.0), (2.2, 9.1));
        assert_eq!(m.covers(), (2.0, 5.0, 4.0, 5.0));
    }
}
