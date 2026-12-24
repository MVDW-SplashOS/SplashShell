//! Places on the desktop: one grid of squares for the widgets and the icons,
//! so that all of it lines up. An icon has one square, a small widget two by
//! two. The squares are as large as fits the screen best; what is left over
//! is around the grid.

use gtk::prelude::*;

/// A column and a row. Those from 0 count from the left and the top, those
/// from -1 down from the right and the bottom: they stay there on another
/// screen, and in another size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub col: i32,
    pub row: i32,
}

/// How many squares something has: columns, rows.
pub type Span = (i32, i32);

/// The squares something is on, counted from the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub col: i32,
    pub row: i32,
    pub span: Span,
}

impl Block {
    fn meets(&self, o: &Block) -> bool {
        self.col < o.col + o.span.0 && o.col < self.col + self.span.0 && self.row < o.row + o.span.1 && o.row < self.row + self.span.1
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The corner `free` starts in.
#[derive(Clone, Copy, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
}

/// The least there is around the grid.
const MARGIN: i32 = 16;
/// From one square to the next.
const STEPS: std::ops::RangeInclusive<i32> = 100..=112;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub x: i32,
    pub y: i32,
    pub cols: i32,
    pub rows: i32,
    /// from one square to the next, and what of that is between them
    pub step: i32,
    pub gap: i32,
}

impl Grid {
    /// All of a screen, but for the bar.
    pub fn new((w, h): (i32, i32), bar: i32) -> Grid {
        let (w, h) = (w - 2 * MARGIN, h - bar - 2 * MARGIN);
        // the drawings of the widgets are made for 160 with 16 between them
        let gap = |step: i32| (step as f64 * 2.0 / 11.0).round() as i32;
        let left = |length: i32, step: i32| (length + gap(step)).rem_euclid(step);
        let step = STEPS.min_by_key(|s| left(w, *s).max(left(h, *s))).expect("some");
        let gap = gap(step);
        let count = |length: i32| ((length + gap) / step).max(0);
        Grid { x: MARGIN + left(w, step) / 2, y: bar + MARGIN + left(h, step) / 2, cols: count(w), rows: count(h), step, gap }
    }

    pub fn block(&self, slot: Slot, span: Span) -> Block {
        let from = |n: i32, count: i32, size: i32| if n < 0 { count - size + n + 1 } else { n };
        Block { col: from(slot.col, self.cols, span.0), row: from(slot.row, self.rows, span.1), span }
    }

    /// How large something is that has so many squares.
    pub fn size(&self, (cols, rows): Span) -> (i32, i32) {
        (cols * self.step - self.gap, rows * self.step - self.gap)
    }

    /// Where something is.
    pub fn place(&self, slot: Slot, span: Span) -> Area {
        let (b, (w, h)) = (self.block(slot, span), self.size(span));
        Area { x: self.x + b.col * self.step, y: self.y + b.row * self.step, w, h }
    }

    /// On the screen, and clear of what is there?
    pub fn fits(&self, b: &Block, taken: &[Block]) -> bool {
        b.col >= 0 && b.row >= 0 && b.col + b.span.0 <= self.cols && b.row + b.span.1 <= self.rows && !taken.iter().any(|t| b.meets(t))
    }

    fn all(&self, span: Span) -> impl Iterator<Item = Block> {
        let (cols, rows) = (self.cols - span.0 + 1, self.rows - span.1 + 1);
        (0..cols).flat_map(move |col| (0..rows).map(move |row| Block { col, row, span }))
    }

    /// The free place nearest to `x`,`y` (its top left corner). It counts
    /// from the sides that are nearest.
    pub fn nearest(&self, span: Span, (x, y): (f64, f64), taken: &[Block]) -> Option<Slot> {
        let away = |b: &Block| (((self.x + b.col * self.step) as f64) - x).hypot(((self.y + b.row * self.step) as f64) - y);
        let b = self.all(span).filter(|b| self.fits(b, taken)).min_by(|a, b| away(a).total_cmp(&away(b)))?;
        let side = |n: i32, count: i32, size: i32| if 2 * n + size > count { n + size - count - 1 } else { n };
        Some(Slot { col: side(b.col, self.cols, span.0), row: side(b.row, self.rows, span.1) })
    }

    /// The first free place, column by column from a corner.
    pub fn free(&self, span: Span, corner: Corner, taken: &[Block]) -> Option<Slot> {
        let all = self.all(span).map(|b| Slot { col: if corner == Corner::TopRight { -1 - b.col } else { b.col }, row: b.row });
        let mut all = all.filter(|slot| self.fits(&self.block(*slot, span), taken));
        all.next()
    }
}

/// The squares of the grid, seen while something is dragged: as in the menu
/// of windows (windows.rs).
pub fn squares(grid: Grid, (w, h): (i32, i32)) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().content_width(w).content_height(h).can_target(false).css_classes(["desktop-squares"]).build();
    area.set_draw_func(move |_, cr, _, _| {
        let side = (grid.step - grid.gap) as f64;
        for col in 0..grid.cols {
            for row in 0..grid.rows {
                let (x, y) = ((grid.x + col * grid.step) as f64, (grid.y + row * grid.step) as f64);
                crate::windows::rounded(cr, x, y, side, side, 18.0);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
                let _ = cr.fill_preserve();
                // seen on a white wallpaper too
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.10);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            }
        }
    });
    area
}

/// What shows where the thing that is dragged will go.
pub fn outline(small: bool) -> gtk::Box {
    let outline = gtk::Box::builder().can_target(false).css_classes(["desktop-target"]).build();
    if small {
        outline.add_css_class("small");
    }
    outline
}

/// Close a menu, and take it off its parent when nothing asks for it any
/// more: when the pointer was over it, GTK looks for its surface at the next
/// layout, and crashes when that is gone already.
pub fn retire(menu: gtk::PopoverMenu) {
    menu.popdown();
    gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
        if menu.parent().is_some() {
            menu.unparent();
        }
    });
}

/// A place in a file: far more than there are on any screen is a mistake.
pub fn parse(col: &str, row: &str) -> Option<Slot> {
    let n = |s: &str| s.parse::<i32>().ok().filter(|n| (-1000..1000).contains(n));
    Some(Slot { col: n(col)?, row: n(row)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [(i32, i32); 9] = [(1280, 720), (1280, 800), (1366, 768), (1536, 864), (1920, 1080), (1920, 1200), (2560, 1440), (3440, 1440), (1080, 1920)];
    const SPANS: [Span; 4] = [(1, 1), (2, 2), (4, 2), (4, 4)];

    fn grid(screen: (i32, i32)) -> Grid {
        Grid::new(screen, 32)
    }

    #[test]
    fn fills_the_screen() {
        for (w, h) in SCREENS {
            let g = grid((w, h));
            for span in SPANS {
                let first = g.place(Slot { col: 0, row: 0 }, span);
                let last = g.place(Slot { col: -1, row: -1 }, span);
                let (left, top, right, bottom) = (first.x, first.y - 32, w - last.x - last.w, h - last.y - last.h);
                // as much on both sides, and not much
                assert!((left - right).abs() <= 1 && (top - bottom).abs() <= 1, "{w}x{h} {g:?}");
                assert!(left.min(top) >= MARGIN && left.max(top) <= 40, "{w}x{h}: {left} {top} {g:?}");
            }
        }
    }

    #[test]
    fn everything_lines_up() {
        for screen in SCREENS {
            let g = grid(screen);
            let icon = |col, row| g.place(Slot { col, row }, (1, 1));
            // a large widget begins and ends where four icons do, also when
            // it is counted from the other side
            for (col, row) in [(1, 1), (-1, -1), (2, -2)] {
                let a = g.place(Slot { col, row }, (4, 4));
                let b = g.block(Slot { col, row }, (4, 4));
                let (first, last) = (icon(b.col, b.row), icon(b.col + 3, b.row + 3));
                assert_eq!((a.x, a.y, a.x + a.w, a.y + a.h), (first.x, first.y, last.x + last.w, last.y + last.h));
            }
            assert_eq!(icon(0, 0), icon(-g.cols, -g.rows));
        }
    }

    #[test]
    fn reaches_every_side() {
        for (w, h) in SCREENS {
            let g = grid((w, h));
            for span in SPANS {
                let drop = |x: i32, y: i32| g.nearest(span, (x as f64, y as f64), &[]).unwrap();
                assert_eq!(drop(-50, -50), Slot { col: 0, row: 0 });
                assert_eq!(drop(w, h), Slot { col: -1, row: -1 });
            }
        }
    }

    #[test]
    fn beside_what_is_there() {
        let g = grid((1280, 900));
        let there = g.block(Slot { col: -1, row: -1 }, (4, 4));
        let at = g.place(Slot { col: -1, row: -1 }, (4, 4));
        let slot = g.nearest((2, 2), (at.x as f64 + 10.0, at.y as f64 + 100.0), &[there]).unwrap();
        let b = g.block(slot, (2, 2));
        assert!(g.fits(&b, &[there]) && b.col + 2 == there.col, "{b:?} {there:?}");
        // nothing left, and too large
        let all = Block { col: 0, row: 0, span: (g.cols, g.rows) };
        assert_eq!(g.nearest((1, 1), (0.0, 0.0), &[all]), None);
        assert_eq!(g.free((1, 1), Corner::TopLeft, &[all]), None);
        assert_eq!(grid((300, 900)).nearest((4, 4), (0.0, 0.0), &[]), None);
        assert_eq!(grid((20, 20)).free((1, 1), Corner::TopLeft, &[]), None);
    }

    #[test]
    fn from_a_corner() {
        let g = grid((1280, 800));
        let mut taken = Vec::new();
        for i in 0..20 {
            let slot = g.free((1, 1), Corner::TopRight, &taken).unwrap();
            assert_eq!(slot, Slot { col: -1 - i / g.rows, row: i % g.rows });
            taken.push(g.block(slot, (1, 1)));
        }
        assert_eq!(g.free((2, 2), Corner::TopLeft, &taken), Some(Slot { col: 0, row: 0 }));
    }
}
