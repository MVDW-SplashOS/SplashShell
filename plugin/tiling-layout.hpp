#pragma once
/*
 * Where tiled windows go: the first has one side of the screen, the others
 * share the other side, below each other and in more columns when they do not
 * fit. On a standing screen the first is above the others. No Wayfire in
 * here: test-tiling-layout.cpp.
 */
#include <algorithm>
#include <numeric>
#include <utility>
#include <vector>

namespace splash::tiling
{
struct rect_t
{
    int x = 0, y = 0, width = 0, height = 0;

    bool operator ==(const rect_t& o) const
    {
        return x == o.x && y == o.y && width == o.width && height == o.height;
    }

    bool has(double px, double py) const
    {
        return px >= x && py >= y && px < x + width && py < y + height;
    }

    rect_t turned() const
    {
        return {y, x, height, width};
    }
};

struct window_t
{
    int min_width = 0, min_height = 0;
    /** Its part of its column. */
    double weight = 1;
};

static constexpr double RATIO = 0.5, LEAST = 0.15;

/** `room` in parts by weight, none below its minimum while there is room. */
inline std::vector<int> share(int room, const std::vector<double>& weights, const std::vector<int>& mins)
{
    const size_t n = weights.size();
    std::vector<int> out(n, 0);
    std::vector<bool> fixed(n, false);
    if (std::accumulate(mins.begin(), mins.end(), 0) > room)
    {
        // they cannot all have it
        return share(room, weights, std::vector<int>(n, 0));
    }

    for (bool again = true; again;)
    {
        again = false;
        double left = room, all = 0;
        size_t last = n;
        for (size_t i = 0; i < n; i++)
        {
            (fixed[i] ? left : all) += fixed[i] ? -out[i] : weights[i];
            last = fixed[i] ? last : i;
        }

        int rest = int(left);
        for (size_t i = 0; i < n; i++)
        {
            if (!fixed[i])
            {
                out[i] = (i == last) ? rest : int(left * weights[i] / all);
                rest  -= out[i];
            }
        }

        for (size_t i = 0; i < n; i++)
        {
            if (!fixed[i] && (out[i] < mins[i]))
            {
                out[i]   = mins[i];
                fixed[i] = again = true;
            }
        }
    }

    return out;
}

/** The windows after the first, in this many columns: from, to. */
inline std::pair<size_t, size_t> column(size_t windows, size_t columns, size_t i)
{
    const size_t n = windows - 1;
    return {1 + i * n / columns, 1 + (i + 1) * n / columns};
}

/** The fewest columns in which they fit. */
inline size_t columns(const rect_t& area, int gap, const std::vector<window_t>& windows)
{
    const size_t n = windows.size() - 1;
    for (size_t c = 1; c <= n; c++)
    {
        int wide = windows[0].min_width;
        bool fits = true;
        for (size_t i = 0; i < c; i++)
        {
            auto [from, to] = column(windows.size(), c, i);
            int high = -gap, widest = 0;
            for (size_t w = from; w < to; w++)
            {
                high  += gap + std::max(windows[w].min_height, 1);
                widest = std::max(widest, windows[w].min_width);
            }

            wide += gap + widest;
            fits &= high <= area.height;
        }

        if (wide > area.width)
        {
            return std::max<size_t>(c - 1, 1);
        }

        if (fits)
        {
            return c;
        }
    }

    return std::max<size_t>(n, 1);
}

inline std::vector<rect_t> layout(rect_t area, int gap, double ratio, std::vector<window_t> windows)
{
    std::vector<rect_t> out;
    if (windows.empty())
    {
        return out;
    }

    if (area.height > area.width)
    {
        for (auto& w : windows)
        {
            std::swap(w.min_width, w.min_height);
        }

        for (auto& r : layout(area.turned(), gap, ratio, windows))
        {
            out.push_back(r.turned());
        }

        return out;
    }

    if (windows.size() == 1)
    {
        return {area};
    }

    const size_t c = columns(area, gap, windows);
    std::vector<double> weights = {ratio};
    std::vector<int> mins = {windows[0].min_width};
    for (size_t i = 0; i < c; i++)
    {
        auto [from, to] = column(windows.size(), c, i);
        weights.push_back((1 - ratio) / c);
        mins.push_back(0);
        for (size_t w = from; w < to; w++)
        {
            mins.back() = std::max(mins.back(), windows[w].min_width);
        }
    }

    const auto wide = share(area.width - int(c) * gap, weights, mins);
    int x = area.x;
    out.push_back({x, area.y, wide[0], area.height});
    for (size_t i = 0; i < c; i++)
    {
        x += wide[i] + gap;
        auto [from, to] = column(windows.size(), c, i);
        weights.clear();
        mins.clear();
        for (size_t w = from; w < to; w++)
        {
            weights.push_back(windows[w].weight);
            mins.push_back(windows[w].min_height);
        }

        const auto high = share(area.height - int(to - from - 1) * gap, weights, mins);
        int y = area.y;
        for (int h : high)
        {
            out.push_back({x, y, wide[i + 1], h});
            y += h + gap;
        }
    }

    return out;
}

/** The user made window `i` this large: the others make way, or follow. */
inline void resized(rect_t area, int gap, double& ratio, std::vector<window_t>& windows, size_t i, rect_t to)
{
    if (windows.size() < 2)
    {
        return;
    }

    const auto turn = [&]
    {
        for (auto& w : windows)
        {
            std::swap(w.min_width, w.min_height);
        }
    };
    const bool standing = area.height > area.width;
    if (standing)
    {
        area = area.turned();
        to   = to.turned();
        turn();
    }

    const auto part = [] (double p) { return std::clamp(p, LEAST, 1 - LEAST); };
    const size_t c  = columns(area, gap, windows);
    const double room = area.width - double(c) * gap;
    ratio = part(i == 0 ? to.width / room : 1 - to.width * double(c) / room);
    for (size_t n = 0; (i > 0) && (n < c); n++)
    {
        auto [from, end] = column(windows.size(), c, n);
        if ((i < from) || (i >= end) || (end - from < 2))
        {
            continue;
        }

        double others = 0;
        for (size_t w = from; w < end; w++)
        {
            others += w == i ? 0 : windows[w].weight;
        }

        const double p = part(to.height / (area.height - double(end - from - 1) * gap));
        windows[i].weight = others * p / (1 - p);
    }

    if (standing)
    {
        turn();
    }
}

/** The nearest one in a direction (-1, 0 or 1 each); -1: none. */
inline int beside(const rect_t& from, const std::vector<rect_t>& all, int dx, int dy)
{
    int best = -1;
    double least = 0;
    const double cx = from.x + from.width / 2.0, cy = from.y + from.height / 2.0;
    for (size_t i = 0; i < all.size(); i++)
    {
        const double x = all[i].x + all[i].width / 2.0 - cx, y = all[i].y + all[i].height / 2.0 - cy;
        const double along = x * dx + y * dy, across = std::abs(dx ? y : x);
        // what lies across is only taken when it also lies beside it
        const bool level = dx ? (all[i].y < from.y + from.height) && (from.y < all[i].y + all[i].height) :
            (all[i].x < from.x + from.width) && (from.x < all[i].x + all[i].width);
        const double far = along + across / 8;
        if ((all[i] == from) || !level || (along < 1) || ((best >= 0) && (far >= least)))
        {
            continue;
        }

        best  = int(i);
        least = far;
    }

    return best;
}
}
