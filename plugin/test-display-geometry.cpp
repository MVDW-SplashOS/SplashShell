/* Tests of display-geometry.hpp: meson test -C plugin/build */
#undef NDEBUG
#include "display-geometry.hpp"
#include <cassert>
#include <cstdio>

using namespace splash;

static bool near(double a, double b, double eps = 0.6)
{
    if (std::abs(a - b) > eps)
    {
        std::printf("%f != %f\n", a, b);
        return false;
    }

    return true;
}

/** px layout for monitors that stand like `mm` */
static std::vector<screen_t> screens(const std::vector<rect_t>& mm, const std::vector<vec_t>& px)
{
    auto rects = arrange_like(mm, px, 0, true);
    std::vector<screen_t> s;
    for (size_t i = 0; i < mm.size(); i++)
    {
        s.push_back({rects[i], mm[i]});
    }

    return s;
}

/** Two 27" monitors next to each other, 1080p and 1440p. */
static void same_size_different_resolution()
{
    auto size = size_from_diagonal(27, 1920, 1080);
    auto also = size_from_diagonal(27, 2560, 1440);
    assert(near(size.x, 597.7) && near(size.y, 336.2) && near(also.x, size.x) && near(also.y, size.y));
    auto s = screens(row({size, also}), {{1920, 1080}, {2560, 1440}});
    assert(near(s[0].px.x, 0) && near(s[1].px.x, 1920));
    assert(near(s[0].px.y, 180) && near(s[1].px.y, 0));

    /* every height comes out at the same height, both ways, corners too */
    for (double h : {0.0, 0.1, 0.5, 0.9, 0.999})
    {
        auto there = *move_pointer(s, {1915, 180 + h * 1080}, {10, 0});
        assert(s[1].px.contains(there.x, there.y));
        assert(near(there.y / 1440, h, 0.002));
        auto back = *move_pointer(s, {1925, h * 1440}, {-10, 0});
        assert(s[0].px.contains(back.x, back.y));
        assert(near((back.y - 180) / 1080, h, 0.002));
    }

    /* what is left of the movement covers the same distance on the desk */
    auto p = *move_pointer(s, {1910, 720}, {40, 0});
    assert(near(p.x - 1920, 30 * 2560.0 / 1920));

    /* on one monitor: plain addition */
    p = *move_pointer(s, {100, 300}, {7, -3});
    assert(p.x == 107 && p.y == 297);

    /* outer edges stop it, it slides along them */
    p = *move_pointer(s, {5, 300}, {-50, 20});
    assert(near(p.x, 0) && near(p.y, 320));
    p = *move_pointer(s, {4475, 1435}, {50, 50});
    assert(s[1].px.contains(p.x, p.y) && near(p.x, 4480) && near(p.y, 1440));

    /* one fast movement across both */
    p = *move_pointer(s, {100, 720}, {9000, 0});
    assert(near(p.x, 4480) && near(p.y, 720));

    assert(!move_pointer(s, {-10, 0}, {1, 1}));
    assert(near(speed_factor(s[0], s[1]), 0.75, 0.01));
    assert(near(speed_factor(s[1], s[1]), 1, 0.001));
}

/** A small laptop below, off centre: the edge beside it is closed. */
static void laptop_below()
{
    std::vector<rect_t> mm = {{0, 0, 600, 340}, {150, 340, 300, 190}};
    auto s = screens(mm, {{2560, 1440}, {1920, 1200}});
    assert(near(s[1].px.y, 1440) && near(s[1].px.x + 960, 1280, 1));
    auto p = *move_pointer(s, {1280, 1435}, {0, 20});
    assert(s[1].px.contains(p.x, p.y) && near(p.x, 1280, 1));
    p = *move_pointer(s, {200, 1435}, {30, 20}); // left of the laptop
    assert(s[0].px.contains(p.x, p.y) && near(p.x, 230));
    /* its left end is a quarter along the big monitor */
    p = *move_pointer(s, {645, 1435}, {0, 20});
    assert(s[1].px.contains(p.x, p.y) && p.x - s[1].px.x < 50);
    p = *move_pointer(s, {s[1].px.x + 3, 1500}, {0, -200});
    assert(s[0].px.contains(p.x, p.y) && near(p.x, 645, 3));
}

static void arrangements()
{
    /* scales that make both monitors 1:1 */
    auto r = arrange_like(row({{600, 340}, {600, 340}}), {{1920, 1080}, {1920, 1080}}, 1, true);
    assert(r[0].x == 0 && r[1].x == 1920 && r[0].y == 0 && r[1].y == 0);

    /* gaps close, nothing overlaps, in a crowded arrangement */
    std::vector<rect_t> mm = {{0, 0, 600, 340}, {600, 100, 300, 500}, {0, 340, 600, 340}, {-310, 0, 300, 180}};
    r = arrange_like(mm, {{1920, 1080}, {1440, 2560}, {3840, 2160}, {1366, 768}}, 0, true);
    for (size_t i = 0; i < r.size(); i++)
    {
        assert(r[i].x >= 0 && r[i].y >= 0);
        bool touches = false;
        for (size_t j = 0; j < r.size(); j++)
        {
            assert(i == j || !r[i].overlaps(r[j]));
            touches |= i != j && side_of(r[i], r[j]).second == 0;
        }

        assert(touches);
    }

    /* pixels back to millimetres (an arrangement from wayfire.ini) */
    r = arrange_like({{0, 0, 1920, 1080}, {1920, 0, 1920, 1080}}, {{600, 340}, {300, 170}}, 0, false);
    assert(near(r[1].x, 600) && near(r[1].y, 85));

    assert(arrange_like({}, {}, 0, true).empty());
}

static void sizes()
{
    assert(plausible_size(597, 336, 2560, 1440));
    assert(plausible_size(344, 215, 1920, 1200));
    assert(!plausible_size(0, 0, 1920, 1080));
    assert(!plausible_size(160, 90, 1920, 1080));
    assert(!plausible_size(16, 9, 1920, 1080));
    assert(!plausible_size(520, 520, 1920, 1080));
}

int main()
{
    same_size_different_resolution();
    laptop_below();
    arrangements();
    sizes();
    std::puts("ok");
}
