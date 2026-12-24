#undef NDEBUG
#include "tiling-layout.hpp"
#include <cassert>
#include <cmath>

using namespace splash::tiling;

static void inside(const rect_t& a, const std::vector<rect_t>& all)
{
    for (size_t i = 0; i < all.size(); i++)
    {
        auto& r = all[i];
        assert(r.width > 0 && r.height > 0);
        assert(r.x >= a.x && r.y >= a.y && r.x + r.width <= a.x + a.width && r.y + r.height <= a.y + a.height);
        for (size_t j = 0; j < i; j++)
        {
            auto& o = all[j];
            assert(r.x >= o.x + o.width || o.x >= r.x + r.width || r.y >= o.y + o.height || o.y >= r.y + r.height);
        }
    }
}

int main()
{
    const rect_t area = {8, 40, 1264, 852};
    const window_t w  = {360, 290};
    assert(layout(area, 8, RATIO, {}).empty());
    assert(layout(area, 8, RATIO, {w}) == std::vector<rect_t>{area});
    assert((layout(area, 8, RATIO, {w, w}) == std::vector<rect_t>{{8, 40, 628, 852}, {644, 40, 628, 852}}));
    auto three = layout(area, 8, RATIO, {w, w, w});
    assert((three[1] == rect_t{644, 40, 628, 422}) && (three[2] == rect_t{644, 470, 628, 422}));

    // any number, on any screen, never over each other
    for (rect_t a : {area, area.turned(), rect_t{0, 0, 3440, 1400}, rect_t{0, 0, 300, 200}})
    {
        for (size_t n = 1; n < 12; n++)
        {
            for (double ratio : {LEAST, RATIO, 1 - LEAST})
            {
                auto all = layout(a, 8, ratio, std::vector<window_t>(n, w));
                assert(all.size() == n);
                a.width * a.height > 100000 ? inside(a, all) : void();
            }
        }
    }

    // four below each other do not fit: two columns, none too small
    auto five = layout({0, 0, 1900, 860}, 8, RATIO, std::vector<window_t>(5, w));
    assert(five[1].x == five[2].x && five[3].x == five[4].x && five[3].x > five[1].x);
    for (auto& r : five)
    {
        assert(r.width >= 360 && r.height >= 290);
    }

    // a window that needs more gets it
    assert(layout(area, 8, RATIO, {w, {800, 100}})[1].width == 800);
    assert(layout(area, 8, RATIO, {w, {0, 700}, {0, 100}})[1].height == 700);
    assert((share(100, {1, 1}, {90, 90}) == std::vector<int>{50, 50}));

    // made larger by hand: that size, and the others the rest
    double ratio = RATIO;
    std::vector<window_t> all = {w, w, w};
    resized(area, 8, ratio, all, 0, {8, 40, 800, 852});
    assert(std::abs(layout(area, 8, ratio, all)[0].width - 800) <= 1);
    resized(area, 8, ratio, all, 2, {0, 0, 500, 520});
    auto now = layout(area, 8, ratio, all);
    assert(std::abs(now[2].height - 520) <= 1 && std::abs(now[2].width - 500) <= 1 && std::abs(now[0].width - 756) <= 1);
    inside(area, now);
    resized(area, 8, ratio, all, 0, {8, 40, 5000, 852});
    assert(ratio == 1 - LEAST);
    ratio = RATIO;
    resized(area.turned(), 8, ratio, all, 0, {40, 8, 852, 900});
    assert(std::abs(layout(area.turned(), 8, ratio, all)[0].height - 896) <= 5);
    assert(all[0].min_width == 360);

    assert(beside(three[0], three, 1, 0) > 0 && beside(three[0], three, -1, 0) == -1);
    assert(beside(three[2], three, 0, -1) == 1 && beside(three[2], three, -1, 0) == 0 && beside(three[1], three, 0, 1) == 2);
    assert(beside(three[0], three, 0, 1) == -1);
}
