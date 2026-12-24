//! Places on the desktop, for the widgets and the icons: a grid that starts
//! at all four sides of the screen. What does not divide by the size of a
//! cell is left over in the middle, so that things can stand along the right
//! and the bottom as well as along the left and the top.

use gtk::prelude::*;

/// A column and a row. Those from 0 count from the left and the top, those
/// from -1 down from the right and the bottom: they stay there on another
/// screen, and in another size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub col: i32,
    pub row: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    /// Is there less than `gap` between them?
    fn near(&self, o: &Area, gap: i32) -> bool {
        self.x < o.x + o.w + gap && o.x < self.x + self.w + gap && self.y < o.y + o.h + gap && o.y < self.y + self.h + gap
    }
}

/// The corner `free` starts in.
#[derive(Clone, Copy, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
}

#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub area: Area,
    pub cell: i32,
    pub gap: i32,
}

impl Grid {
    /// All of a screen, but for the bar and a margin.
    pub fn new((w, h): (i32, i32), bar: i32, margin: i32, cell: i32, gap: i32) -> Grid {
        Grid { area: Area { x: margin, y: bar + margin, w: w - 2 * margin, h: h - bar - 2 * margin }, cell, gap }
    }

    fn step(&self) -> i32 {
        self.cell + self.gap
    }

    /// Where something of this size is.
    pub fn place(&self, slot: Slot, (w, h): (i32, i32)) -> Area {
        let along = |n: i32, from: i32, length: i32, size: i32| if n < 0 { from + length - size + (n + 1) * self.step() } else { from + n * self.step() };
        Area { x: along(slot.col, self.area.x, self.area.w, w), y: along(slot.row, self.area.y, self.area.h, h), w, h }
    }

    /// On the screen, and clear of what is there?
    pub fn fits(&self, place: &Area, taken: &[Area]) -> bool {
        let a = &self.area;
        place.x >= a.x && place.y >= a.y && place.x + place.w <= a.x + a.w && place.y + place.h <= a.y + a.h && !taken.iter().any(|t| place.near(t, self.gap))
    }

    /// How many fit in this length.
    fn count(&self, length: i32, size: i32) -> i32 {
        if size > length { 0 } else { (length - size) / self.step() + 1 }
    }

    /// The free place nearest to `x`,`y` (its top left corner).
    pub fn nearest(&self, size: (i32, i32), (x, y): (f64, f64), taken: &[Area]) -> Option<Slot> {
        // each half of the screen keeps to its own side, or neighbours would
        // be a little out of line; the other side only fills up the middle
        let lines = |length: i32, from: i32, size: i32, at: f64| {
            let n = self.count(length, size);
            (-n..n).map(move |i| {
                let v = if i < 0 { from + length - size + (i + 1) * self.step() } else { from + i * self.step() };
                let far = 2 * (v - from) + size > length;
                let away = (v as f64 - at).abs() + if far == (i < 0) { 0.0 } else { self.step() as f64 / 2.0 };
                (i, away)
            }).collect::<Vec<_>>()
        };
        let (cols, rows) = (lines(self.area.w, self.area.x, size.0, x), lines(self.area.h, self.area.y, size.1, y));
        let all = cols.iter().flat_map(|&(col, dx)| rows.iter().map(move |&(row, dy)| (Slot { col, row }, dx.hypot(dy))));
        all.filter(|(slot, _)| self.fits(&self.place(*slot, size), taken)).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(slot, _)| slot)
    }

    /// The first free place, column by column from a corner.
    pub fn free(&self, size: (i32, i32), corner: Corner, taken: &[Area]) -> Option<Slot> {
        let (cols, rows) = (self.count(self.area.w, size.0), self.count(self.area.h, size.1));
        let all = (0..cols).flat_map(|c| (0..rows).map(move |row| Slot { col: if corner == Corner::TopRight { -1 - c } else { c }, row }));
        let mut all = all.filter(|slot| self.fits(&self.place(*slot, size), taken));
        // things that keep to the other sides can be in the way of all of these
        all.next().or_else(|| {
            let at = self.place(Slot { col: if corner == Corner::TopRight { -1 } else { 0 }, row: 0 }, size);
            self.nearest(size, (at.x as f64, at.y as f64), taken)
        })
    }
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

    const SCREENS: [(i32, i32); 6] = [(1280, 800), (1280, 900), (1920, 1080), (2560, 1800), (1080, 1920), (3840, 2160)];
    const SMALL: (i32, i32) = (160, 160);
    const LARGE: (i32, i32) = (336, 336);

    fn grid(screen: (i32, i32)) -> Grid {
        Grid::new(screen, 32, 24, 160, 16)
    }

    #[test]
    fn reaches_every_side() {
        for (w, h) in SCREENS {
            let g = grid((w, h));
            for size in [SMALL, (336, 160), LARGE] {
                let drop = |x: i32, y: i32| g.place(g.nearest(size, (x as f64, y as f64), &[]).unwrap(), size);
                let (right, bottom) = (w - 24 - size.0, h - 24 - size.1);
                assert_eq!(drop(-50, -50), Area { x: 24, y: 56, w: size.0, h: size.1 });
                assert_eq!(drop(right + 60, bottom + 60), Area { x: right, y: bottom, w: size.0, h: size.1 }, "{w}x{h}");
                assert_eq!((drop(right - 9, 60).x, drop(30, bottom - 9).y), (right, bottom), "{w}x{h}");
            }
        }
    }

    #[test]
    fn neighbours_line_up() {
        for screen in SCREENS {
            let g = grid(screen);
            // along the right side, dropped carelessly
            let mut taken: Vec<Area> = Vec::new();
            for i in 0..3 {
                let at = ((screen.0 - 190 - 176 * i) as f64 + 40.0, 90.0);
                let a = g.place(g.nearest(SMALL, at, &taken).unwrap(), SMALL);
                taken.push(a);
            }
            assert!(taken.windows(2).all(|t| t[0].x - t[1].x == 176 && t[0].y == t[1].y), "{screen:?} {taken:?}");
        }
    }

    #[test]
    fn beside_what_is_there() {
        let g = grid((1280, 900));
        let there = g.place(Slot { col: -1, row: -1 }, LARGE);
        let slot = g.nearest(SMALL, (there.x as f64 + 10.0, there.y as f64 + 100.0), &[there]).unwrap();
        let a = g.place(slot, SMALL);
        assert!(g.fits(&a, &[there]) && a.x + a.w + 16 == there.x, "{a:?} {there:?}");
        // nothing left, and too large
        assert_eq!(g.nearest(SMALL, (0.0, 0.0), &[g.area]), None);
        assert_eq!(g.free(SMALL, Corner::TopLeft, &[g.area]), None);
        assert_eq!(grid((300, 900)).nearest(LARGE, (0.0, 0.0), &[]), None);
    }

    #[test]
    fn from_a_corner() {
        let g = grid((1280, 800));
        let mut taken = Vec::new();
        for i in 0..20 {
            let slot = g.free(SMALL, Corner::TopRight, &taken).unwrap();
            assert_eq!(slot, Slot { col: -1 - i / 4, row: i % 4 });
            taken.push(g.place(slot, SMALL));
        }
        assert_eq!(g.free(SMALL, Corner::TopLeft, &taken), Some(Slot { col: 0, row: 0 }));
        // also between things from both sides
        while let Some(slot) = g.free(SMALL, Corner::TopLeft, &taken) {
            taken.push(g.place(slot, SMALL));
        }
        assert_eq!(g.nearest(SMALL, (0.0, 0.0), &taken), None);
    }
}
