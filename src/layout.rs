//! Where things sit in the overview, in screen coordinates. Shared by the
//! background (which draws the workspace card), the overview (search, dash,
//! clickable neighbour cards) and the scale margin, so they always agree.
//!
//! Proportions follow GNOME 47: the workspace card is ~69% of the screen
//! height at the screen's aspect ratio, centered, below the search field and
//! above the dash; neighbouring workspaces peek in from the sides.

/// Height of the top bar (style.css keeps it at this).
pub const BAR_HEIGHT: i32 = 32;
pub const SEARCH_TOP: i32 = BAR_HEIGHT + 18;
pub const SEARCH_HEIGHT: i32 = 36;
pub const DASH_HEIGHT: i32 = 80;
pub const DASH_BOTTOM: i32 = 14;
pub const CARD_GAP: f32 = 28.0;
pub const CARD_RADIUS: f32 = 20.0;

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

/// The current workspace's card in the overview.
pub fn card(screen_w: i32, screen_h: i32) -> Rect {
    let (w, h) = (screen_w as f32, screen_h as f32);
    let top = (SEARCH_TOP + SEARCH_HEIGHT) as f32 + 24.0;
    let bottom_limit = h - (DASH_BOTTOM + DASH_HEIGHT) as f32 - 28.0;
    let card_h = (h * 0.69).min(bottom_limit - top).max(100.0);
    let card_w = card_h * w / h;
    Rect { x: (w - card_w) / 2.0, y: top, w: card_w, h: card_h }
}

/// A neighbour's card: `side` -1 = left, +1 = right.
pub fn neighbour(card: Rect, side: f32) -> Rect {
    Rect { x: card.x + side * (card.w + CARD_GAP), ..card }
}

/// scale's outer_margin (one value for all sides, inside the work area
/// below the bar) that keeps the arranged windows inside the card.
pub fn scale_margin(screen_w: i32, screen_h: i32) -> i32 {
    let c = card(screen_w, screen_h);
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
    fn card_and_neighbours() {
        let c = card(1280, 800);
        assert!(c.y > (SEARCH_TOP + SEARCH_HEIGHT) as f32);
        assert!((c.x * 2.0 + c.w - 1280.0).abs() < 0.01, "centered");
        assert!((c.w / c.h - 1.6).abs() < 0.01, "screen aspect");
        let l = neighbour(c, -1.0);
        let r = neighbour(c, 1.0);
        assert_eq!(l.x, c.x - c.w - CARD_GAP);
        assert_eq!(r.x, c.x + c.w + CARD_GAP);
        assert!((Rect::lerp(l, r, 0.5).x - c.x).abs() < 0.01);
        // tiny screens keep a usable card
        assert_eq!(card(200, 150).h, 100.0);
    }

    #[test]
    fn scale_margin_keeps_windows_in_the_card() {
        let m = scale_margin(1280, 800);
        let c = card(1280, 800);
        assert!(m as f32 >= c.x);
        assert!(m as f32 >= 800.0 - (c.y + c.h));
    }
}
