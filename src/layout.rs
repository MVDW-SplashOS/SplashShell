//! Where things sit in the overview, in screen coordinates. Shared by the
//! background (which draws the workspace card without the plugin), the
//! overview (search, dash, app grid, clickable neighbour cards), the
//! splash-overview plugin (told over IPC) and the scale margin, so they
//! always agree.
//!
//! The numbers are GNOME 47's (js/ui/overviewControls.js, workspacesView.js
//! and the gnome-shell theme):
//!   - the controls start below the 32px panel; `spacing` is 2% of the
//!     height left;
//!   - the search entry: 12px from the top, 36px tall, 24em wide, 6px
//!     below it;
//!   - the dash at the bottom: 12px padding around 64px icons in 6px padded
//!     tiles, 12px off the screen edge, at most 16% of the height (smaller
//!     icons on small screens);
//!   - the workspace card fills what is left between them (0.6 spacing
//!     above, 1 spacing below) at the screen's aspect, centered; with more
//!     than two workspaces a strip of thumbnails (5% of the height) sits
//!     above it;
//!   - neighbours are 24..80px away (more when there is room), cards are
//!     rounded 30px at full size, scaled with the card.

/// Height of the top bar (SplashAdwaita's .panel keeps it at this).
pub const BAR_HEIGHT: i32 = 32;
/// The search entry: margin above, height, margin below, width (24em).
pub const SEARCH_MARGIN_TOP: i32 = 12;
pub const SEARCH_HEIGHT: i32 = 36;
pub const SEARCH_MARGIN_BOTTOM: i32 = 6;
pub const SEARCH_WIDTH: i32 = 352;
pub const SEARCH_TOP: i32 = BAR_HEIGHT + SEARCH_MARGIN_TOP;
/// The search block, margins included.
const SEARCH_BLOCK: i32 = SEARCH_MARGIN_TOP + SEARCH_HEIGHT + SEARCH_MARGIN_BOTTOM;
/// Dash: background padding, item (tile) padding, distance from the edge.
pub const DASH_PADDING: i32 = 12;
pub const DASH_ITEM_PADDING: i32 = 6;
pub const DASH_BOTTOM: i32 = 12;
const DASH_ICON_SIZES: [i32; 6] = [16, 22, 24, 32, 48, 64];
/// GNOME's workspace spacing bounds and corner radius (at full size).
const GAP_MIN: f32 = 24.0;
const GAP_MAX: f32 = 80.0;
const CARD_RADIUS_FULL: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn lerp(a: Rect, b: Rect, t: f32) -> Rect {
        Rect {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
            w: a.w + (b.w - a.w) * t,
            h: a.h + (b.h - a.h) * t,
        }
    }
}

/// GNOME: spacing between the overview's rows, 2% of the height below
/// the panel.
pub fn spacing(screen_h: i32) -> i32 {
    ((screen_h - BAR_HEIGHT).max(0) as f32 * 0.02).round() as i32
}

/// The dash icon size: the largest of GNOME's sizes whose dash fits in
/// 16% of the height.
pub fn dash_icon_size(screen_h: i32) -> i32 {
    let max = ((screen_h - BAR_HEIGHT).max(0) as f32 * 0.16).round() as i32;
    DASH_ICON_SIZES
        .iter()
        .rev()
        .copied()
        .find(|&s| dash_total(s) <= max)
        .unwrap_or(DASH_ICON_SIZES[0])
}

/// The dash's height for `icon`, from the screen edge: its background
/// (padding + tile) plus the distance from the edge.
fn dash_total(icon: i32) -> i32 {
    icon + 2 * DASH_ITEM_PADDING + 2 * DASH_PADDING + DASH_BOTTOM
}

/// Height of the workspace thumbnails strip (GNOME: MAX_THUMBNAIL_SCALE).
pub fn thumbnails_height(screen_h: i32) -> i32 {
    ((screen_h - BAR_HEIGHT).max(0) as f32 * 0.05).round() as i32
}

/// Top of the thumbnails strip.
pub fn thumbnails_top(screen_h: i32) -> i32 {
    BAR_HEIGHT + SEARCH_BLOCK + (spacing(screen_h) as f32 * 0.6).round() as i32
}

/// The current workspace's card in the overview; `thumbnails`: the strip
/// of workspace thumbnails is shown above it.
pub fn card(screen_w: i32, screen_h: i32, thumbnails: bool) -> Rect {
    let (w, h) = (screen_w as f32, screen_h as f32);
    let s = spacing(screen_h) as f32;
    let thumbs = if thumbnails {
        thumbnails_height(screen_h) as f32 + (s * 0.4).round()
    } else {
        0.0
    };
    let top = thumbnails_top(screen_h) as f32 + thumbs;
    let bottom = h - dash_total(dash_icon_size(screen_h)) as f32 - s;
    let box_h = (bottom - top).max(100.0);
    // the screen's aspect, fit into the box, centered
    let mut card_h = box_h;
    let mut card_w = card_h * w / h;
    if card_w > w {
        card_w = w;
        card_h = w * h / w.max(1.0);
    }
    Rect { x: (w - card_w) / 2.0, y: top + (box_h - card_h) / 2.0, w: card_w, h: card_h }
}

/// GNOME's gap between workspace cards: what is left beside the card
/// minus 40% of its width, kept within 24..80px.
pub fn card_gap(screen_w: i32, card: Rect) -> f32 {
    let available = (screen_w as f32 - card.w) / 2.0;
    (available - card.w * 0.4).clamp(GAP_MIN, GAP_MAX)
}

/// The card's corner radius: GNOME's 30px, scaled down with the card.
pub fn card_radius(screen_w: i32, card: Rect) -> f32 {
    (CARD_RADIUS_FULL * card.w / screen_w.max(1) as f32).round().max(1.0)
}

/// A neighbour's card: `side` -1 = left, +1 = right.
pub fn neighbour(screen_w: i32, card: Rect, side: f32) -> Rect {
    Rect { x: card.x + side * (card.w + card_gap(screen_w, card)), ..card }
}

/// The app grid / search results area: between the search entry and the
/// dash.
pub fn grid_area(screen_w: i32, screen_h: i32) -> Rect {
    let s = spacing(screen_h) as f32;
    let top = (BAR_HEIGHT + SEARCH_BLOCK) as f32 + s;
    let bottom = screen_h as f32 - dash_total(dash_icon_size(screen_h)) as f32 - s;
    Rect { x: 0.0, y: top, w: screen_w as f32, h: (bottom - top).max(0.0) }
}

/// GNOME's app grid pages: the mode (rows x columns) whose shape is
/// closest to the area's.
pub fn grid_mode(area: Rect) -> (u32, u32) {
    const MODES: [(u32, u32); 4] = [(8, 3), (6, 4), (4, 6), (3, 8)];
    // page padding: 24px top/bottom, 18px left/right
    let ratio = (area.w - 36.0).max(1.0) / (area.h - 48.0).max(1.0);
    MODES
        .iter()
        .copied()
        .min_by(|a, b| {
            let da = (ratio - a.1 as f32 / a.0 as f32).abs();
            let db = (ratio - b.1 as f32 / b.0 as f32).abs();
            da.total_cmp(&db)
        })
        .unwrap()
}

/// The free space left and right of the app grid's `columns`: what they do
/// not need at 160px each, up to 12% of the width.
pub fn grid_side(screen_w: i32, columns: u32) -> i32 {
    ((screen_w - columns as i32 * 160) / 2).clamp(0, screen_w * 12 / 100)
}

/// scale's outer_margin (one value for all sides, inside the work area
/// below the bar) that keeps the arranged windows inside the card.
pub fn scale_margin(screen_w: i32, screen_h: i32) -> i32 {
    let c = card(screen_w, screen_h, false);
    let pad = 18.0;
    let side = c.x + pad;
    let top = c.y - BAR_HEIGHT as f32 + pad;
    let bottom = screen_h as f32 - (c.y + c.h) + pad;
    side.max(top).max(bottom).ceil() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_numbers_at_1280x800() {
        assert_eq!(spacing(800), 15);
        assert_eq!(dash_icon_size(800), 64);
        assert_eq!(dash_total(64) - DASH_BOTTOM, 100);
        let c = card(1280, 800, false);
        // y = 32 + 54 + 9, height = 768 - 112 - 15 - 54 - 9
        assert_eq!((c.y, c.h), (95.0, 578.0));
        assert!((c.x * 2.0 + c.w - 1280.0).abs() < 0.01, "centered");
        assert!((c.w / c.h - 1.6).abs() < 0.01, "screen aspect");
        assert_eq!(card_gap(1280, c), 24.0);
        assert_eq!(card_radius(1280, c), 22.0);
        // thumbnails push the card down and shrink it
        let t = card(1280, 800, true);
        assert_eq!(thumbnails_height(800), 38);
        assert_eq!(t.y, 95.0 + 38.0 + 6.0);
        assert!(t.h < c.h);
    }

    #[test]
    fn small_screens_shrink_the_dash() {
        assert_eq!(dash_icon_size(768), 64);
        assert_eq!(dash_icon_size(600), 32);
        assert!(dash_icon_size(300) <= 24);
        // tiny screens: the card still fits the width
        let tiny = card(200, 150, false);
        assert!(tiny.w <= 200.0 && tiny.x >= 0.0);
    }

    #[test]
    fn neighbours_and_grid() {
        let c = card(1920, 1080, false);
        let gap = card_gap(1920, c);
        assert!((GAP_MIN..=GAP_MAX).contains(&gap));
        let l = neighbour(1920, c, -1.0);
        let r = neighbour(1920, c, 1.0);
        assert_eq!(l.x, c.x - c.w - gap);
        assert_eq!(r.x, c.x + c.w + gap);
        assert!((Rect::lerp(l, r, 0.5).x - c.x).abs() < 0.01);
        // landscape: GNOME's 4 rows x 6 columns or 3 x 8
        let mode = grid_mode(grid_area(1280, 800));
        assert!(mode == (4, 6) || mode == (3, 8), "{mode:?}");
        assert_eq!(grid_side(1440, 8), 80);
        assert_eq!(grid_side(2560, 8), 307);
        assert_eq!(grid_side(1024, 8), 0, "small screens: all of the width");
        assert_eq!(grid_mode(Rect { x: 0.0, y: 0.0, w: 400.0, h: 1000.0 }), (8, 3));
    }

    #[test]
    fn scale_margin_keeps_windows_in_the_card() {
        let m = scale_margin(1280, 800);
        let c = card(1280, 800, false);
        assert!(m as f32 >= c.x);
        assert!(m as f32 >= 800.0 - (c.y + c.h));
    }
}
