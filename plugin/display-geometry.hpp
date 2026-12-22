/*
 * Geometry of the splash-displays plugin, free of Wayfire so that
 * test-display-geometry.cpp can check it.
 *
 * Every monitor is two rectangles: `mm`, where it stands on the desk (the
 * arrangement people see in Settings), and `px`, its place in the
 * compositor's layout (logical pixels). Monitors of the same size can have
 * different resolutions, so the two do not have the same shape.
 */
#pragma once

#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <optional>
#include <string>
#include <vector>

namespace splash
{
struct rect_t
{
    double x = 0, y = 0, w = 0, h = 0;

    double right() const
    {
        return x + w;
    }

    double bottom() const
    {
        return y + h;
    }

    bool contains(double px, double py) const
    {
        return (px >= x) && (px < right()) && (py >= y) && (py < bottom());
    }

    bool overlaps(const rect_t& o) const
    {
        /* sub-pixel overlap is rounding */
        return (std::min(right(), o.right()) - std::max(x, o.x) > 0.5) &&
               (std::min(bottom(), o.bottom()) - std::max(y, o.y) > 0.5);
    }
};

struct vec_t
{
    double x = 0, y = 0;
};

struct screen_t
{
    rect_t px;
    rect_t mm;
};

/* ---- physical size -------------------------------------------------------------- */

constexpr double MM_PER_INCH = 25.4;

/** Panel size for a diagonal, with the shape of the native resolution. */
inline vec_t size_from_diagonal(double inches, double native_w, double native_h)
{
    double diagonal = std::hypot(native_w, native_h);
    if (diagonal <= 0)
    {
        return {0, 0};
    }

    double f = inches * MM_PER_INCH / diagonal;
    return {native_w * f, native_h * f};
}

/**
 * Is the size a monitor reports (EDID) believable? Projectors and VMs
 * report none, some TVs the aspect ratio (160x90) or another panel's size.
 */
inline bool plausible_size(double mm_w, double mm_h, double native_w, double native_h)
{
    if ((mm_w < 60) || (mm_h < 40) || (native_w <= 0) || (native_h <= 0))
    {
        return false;
    }

    if (((mm_w == 160) && ((mm_h == 90) || (mm_h == 100))) || ((mm_w == 1600) && (mm_h == 900)))
    {
        return false;
    }

    double shape = (mm_w / mm_h) / (native_w / native_h);
    return (shape > 0.8) && (shape < 1.25);
}

/* ---- arrangement ---------------------------------------------------------------- */

enum class side_t { LEFT, RIGHT, TOP, BOTTOM };

inline double overlap(double a0, double a1, double b0, double b1)
{
    return std::min(a1, b1) - std::max(a0, b0);
}

/** On which side of `a` is `b`, and how far away (0: they touch). */
inline std::pair<side_t, double> side_of(const rect_t& a, const rect_t& b)
{
    double gap_x = std::max(b.x - a.right(), a.x - b.right());
    double gap_y = std::max(b.y - a.bottom(), a.y - b.bottom());
    if (gap_x >= gap_y)
    {
        side_t side = (b.x + b.w / 2 >= a.x + a.w / 2) ? side_t::RIGHT : side_t::LEFT;
        return {side, std::max(0.0, gap_x) + std::max(0.0, gap_y)};
    }

    side_t side = (b.y + b.h / 2 >= a.y + a.h / 2) ? side_t::BOTTOM : side_t::TOP;
    return {side, std::max(0.0, gap_x) + std::max(0.0, gap_y)};
}

/**
 * Lay out rectangles of `sizes` like `from` (another measure of the same
 * monitors): neighbours stay neighbours, edges touch without gaps or
 * overlaps, and the middle of the edge two neighbours share is at the same
 * relative height on both. Starts with the monitor `anchor`; the result
 * starts at 0,0 and is rounded to whole units if `whole`.
 */
inline std::vector<rect_t> arrange_like(const std::vector<rect_t>& from,
    const std::vector<vec_t>& sizes, size_t anchor, bool whole)
{
    size_t n = from.size();
    std::vector<rect_t> to(n);
    std::vector<bool> placed(n, false);
    if (n == 0)
    {
        return to;
    }

    anchor = std::min(anchor, n - 1);
    for (size_t i = 0; i < n; i++)
    {
        to[i].w = sizes[i].x;
        to[i].h = sizes[i].y;
    }

    placed[anchor] = true;
    for (size_t round = 1; round < n; round++)
    {
        /* the closest pair of a placed and an unplaced monitor */
        size_t p = n, m = n;
        double best = INFINITY;
        side_t side = side_t::RIGHT;
        for (size_t i = 0; i < n; i++)
        {
            for (size_t j = 0; j < n && placed[i]; j++)
            {
                if (placed[j])
                {
                    continue;
                }

                auto [s, distance] = side_of(from[i], from[j]);
                if (distance < best)
                {
                    best = distance;
                    p    = i;
                    m    = j;
                    side = s;
                }
            }
        }

        /* the same, along the shared edge: a0..a1 is the placed one */
        auto along = [] (double a0, double a_len, double b0, double b_len,
                         double to_a0, double to_a_len, double to_b_len)
        {
            double o0 = std::max(a0, b0), o1 = std::min(a0 + a_len, b0 + b_len);
            double mid = (o0 + o1) / 2;
            double at_a = to_a0 + (mid - a0) / a_len * to_a_len;
            double at_b = (mid - b0) / b_len * to_b_len;
            double r    = at_a - at_b;
            /* corner to corner or apart: keep some common edge */
            double keep = std::min({to_a_len, to_b_len, 1.0});
            return std::clamp(r, to_a0 - to_b_len + keep, to_a0 + to_a_len - keep);
        };

        const rect_t &fa = from[p], &fb = from[m];
        const rect_t& a = to[p];
        rect_t& b = to[m];
        if ((side == side_t::LEFT) || (side == side_t::RIGHT))
        {
            b.y = along(fa.y, fa.h, fb.y, fb.h, a.y, a.h, b.h);
            b.x = side == side_t::RIGHT ? a.right() : a.x - b.w;
        } else
        {
            b.x = along(fa.x, fa.w, fb.x, fb.w, a.x, a.w, b.w);
            b.y = side == side_t::BOTTOM ? a.bottom() : a.y - b.h;
        }

        if (whole)
        {
            b.x = std::round(b.x);
            b.y = std::round(b.y);
        }

        /* a third monitor may be in the way now: move on, away from `a` */
        for (size_t guard = 0; guard < n; guard++)
        {
            size_t hit = n;
            for (size_t i = 0; i < n; i++)
            {
                if (placed[i] && to[i].overlaps(b))
                {
                    hit = i;
                }
            }

            if (hit == n)
            {
                break;
            }

            switch (side)
            {
              case side_t::RIGHT:
                b.x = to[hit].right();
                break;

              case side_t::LEFT:
                b.x = to[hit].x - b.w;
                break;

              case side_t::BOTTOM:
                b.y = to[hit].bottom();
                break;

              case side_t::TOP:
                b.y = to[hit].y - b.h;
                break;
            }
        }

        placed[m] = true;
    }

    double min_x = INFINITY, min_y = INFINITY;
    for (auto& r : to)
    {
        min_x = std::min(min_x, r.x);
        min_y = std::min(min_y, r.y);
    }

    for (auto& r : to)
    {
        r.x -= min_x;
        r.y -= min_y;
    }

    return to;
}

/** A row from left to right with the middles at one height: how people put
 * monitors on a desk, and the arrangement until they say otherwise. */
inline std::vector<rect_t> row(const std::vector<vec_t>& sizes)
{
    double height = 0, x = 0;
    for (auto& s : sizes)
    {
        height = std::max(height, s.y);
    }

    std::vector<rect_t> r;
    for (auto& s : sizes)
    {
        r.push_back({x, (height - s.y) / 2, s.x, s.y});
        x += s.x;
    }

    return r;
}

/* ---- the pointer ------------------------------------------------------------------ */

/** Monitors closer than this (their bezels) are neighbours. */
constexpr double MAX_GAP_MM = 40;
/** Rounding in an arrangement. */
constexpr double SLACK_MM = 2;

/** Pointer speed on `s` relative to `primary`: the same movement of the hand
 * covers the same distance on both. */
inline double speed_factor(const screen_t& s, const screen_t& primary)
{
    double here = std::hypot(s.px.w, s.px.h) / std::hypot(s.mm.w, s.mm.h);
    double there = std::hypot(primary.px.w, primary.px.h) / std::hypot(primary.mm.w, primary.mm.h);
    double f = here / there;
    return std::isfinite(f) ? std::clamp(f, 0.25, 4.0) : 1.0;
}

/**
 * Where the pointer at `pos` (layout pixels) goes with `delta`. On one
 * monitor that is pos + delta. Across an edge it goes on in millimetres: it
 * comes out where the neighbour really is, not where its pixels happen to
 * be. An edge without a monitor behind it stops the pointer; it slides
 * along. nullopt: `pos` is on none of the monitors.
 */
inline std::optional<vec_t> move_pointer(const std::vector<screen_t>& screens, vec_t pos, vec_t delta)
{
    size_t cur = screens.size();
    for (size_t i = 0; i < screens.size(); i++)
    {
        if (screens[i].px.contains(pos.x, pos.y))
        {
            cur = i;
        }
    }

    if (cur == screens.size())
    {
        return {};
    }

    if (screens[cur].px.contains(pos.x + delta.x, pos.y + delta.y))
    {
        return vec_t{pos.x + delta.x, pos.y + delta.y};
    }

    const auto& start = screens[cur];
    double fx = start.mm.w / start.px.w, fy = start.mm.h / start.px.h;
    vec_t at{start.mm.x + (pos.x - start.px.x) * fx, start.mm.y + (pos.y - start.px.y) * fy};
    vec_t left{delta.x * fx, delta.y * fy}; // still to go

    for (int step = 0; step < 32; step++)
    {
        const rect_t& r = screens[cur].mm;
        /* how much of the way fits on this monitor, per axis */
        double tx = INFINITY, ty = INFINITY;
        if (left.x > 0)
        {
            tx = (r.right() - at.x) / left.x;
        } else if (left.x < 0)
        {
            tx = (r.x - at.x) / left.x;
        }

        if (left.y > 0)
        {
            ty = (r.bottom() - at.y) / left.y;
        } else if (left.y < 0)
        {
            ty = (r.y - at.y) / left.y;
        }

        double t = std::max(0.0, std::min(tx, ty));
        if (t >= 1)
        {
            at.x += left.x;
            at.y += left.y;
            break;
        }

        at.x  += left.x * t;
        at.y  += left.y * t;
        left.x *= 1 - t;
        left.y *= 1 - t;

        /* the neighbour behind the edge, at this very height */
        bool horizontal = tx <= ty;
        bool forward    = horizontal ? left.x > 0 : left.y > 0;
        size_t next = screens.size();
        double best = INFINITY;
        for (size_t i = 0; i < screens.size(); i++)
        {
            const rect_t& o = screens[i].mm;
            if (i == cur)
            {
                continue;
            }

            double gap, lo, hi, p;
            if (horizontal)
            {
                gap = forward ? o.x - r.right() : r.x - o.right();
                lo  = o.y;
                hi  = o.bottom();
                p   = at.y;
            } else
            {
                gap = forward ? o.y - r.bottom() : r.y - o.bottom();
                lo  = o.x;
                hi  = o.right();
                p   = at.x;
            }

            if ((gap >= -SLACK_MM) && (gap <= MAX_GAP_MM) && (p >= lo) && (p <= hi) && (gap < best))
            {
                best = gap;
                next = i;
            }
        }

        if (next == screens.size())
        {
            (horizontal ? left.x : left.y) = 0;
            continue;
        }

        cur = next;
        const rect_t& o = screens[cur].mm;
        if (horizontal)
        {
            at.x = forward ? o.x : o.right();
        } else
        {
            at.y = forward ? o.y : o.bottom();
        }
    }

    const auto& end = screens[cur];
    /* the far edges are not part of a monitor (wlr_box_closest_point) */
    constexpr double INSIDE = 1.0 / 256;
    double x = end.px.x + (at.x - end.mm.x) / end.mm.w * end.px.w;
    double y = end.px.y + (at.y - end.mm.y) / end.mm.h * end.px.h;
    return vec_t{
        std::clamp(x, end.px.x, end.px.right() - INSIDE),
        std::clamp(y, end.px.y, end.px.bottom() - INSIDE),
    };
}
} // namespace splash
