/*
 * splash-decoration: title bars for the apps that leave them to the desktop
 * (Qt and KDE apps, SDL, mpv), as SplashAdwaita draws those of its own apps:
 * colors, shadow, buttons, the shapes of SplashIcons, the menu of the
 * maximize button. Apps that draw their own are left alone.
 *
 * IPC:
 *   splash-decoration/look {dark, buttons, menu, font}   from splash-shell,
 *       at its start and when one changes: the dark style, GNOME's
 *       button-layout ("appmenu:minimize,maximize,close"), whether the
 *       maximize button opens a menu, and the font of the title
 */
#include <wayfire/core.hpp>
#include <wayfire/output.hpp>
#include <wayfire/plugin.hpp>
#include <wayfire/scene-input.hpp>
#include <wayfire/scene-operations.hpp>
#include <wayfire/scene-render.hpp>
#include <wayfire/seat.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/toplevel-view.hpp>
#include <wayfire/toplevel.hpp>
#include <wayfire/txn/transaction-manager.hpp>
#include <wayfire/util.hpp>
#include <wayfire/view-helpers.hpp>
#include <wayfire/window-manager.hpp>
#include <wayfire/workarea.hpp>
#include <wayfire/plugins/common/cairo-util.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>
#include <wayfire/nonstd/wlroots-full.hpp>

#include "splash-decoration.hpp"

#include <algorithm>
#include <cmath>
#include <list>
#include <map>
#include <sstream>
#include <string>
#include <vector>
#include <linux/input-event-codes.h>

namespace splash
{
/* Sizes of SplashAdwaita: headerbar.default-decoration and windowcontrols. */
static constexpr double BAR    = 37;
static constexpr double RADIUS = 15;
/** The middle of the outer button from the side, and from one to the next. */
static constexpr double FIRST = 19, NEXT = 33;
/** The circle of a button; all of its share of the bar can be clicked. */
static constexpr double CIRCLE = 10;
/** How far outside the window the mouse resizes it, and what is a corner. */
static constexpr double GRIP = 10, CORNER = 20;
/** The shadow outside of the window, and what of it is still not even inside. */
static constexpr double OUT = 54, IN = 48;
/** Moved this far with the button held: a drag. */
static constexpr double DRAG = 4;
static constexpr int64_t DOUBLE_MS = 400;

enum button_t { NOTHING, MINIMIZE, MAXIMIZE, CLOSE };

struct look_t
{
    bool dark = false, menu = true;
    std::vector<button_t> left, right{MINIMIZE, MAXIMIZE, CLOSE};
    std::string font = "Adwaita Sans 11";
    /** Another one after each change. */
    uint32_t version = 0;

    void set_buttons(const std::string& layout)
    {
        auto side = [] (const std::string& names)
        {
            std::vector<button_t> found;
            std::stringstream all(names);
            for (std::string name; std::getline(all, name, ',');)
            {
                const auto what = name == "minimize" ? MINIMIZE : name == "maximize" ? MAXIMIZE :
                    name == "close" ? CLOSE : NOTHING;
                if (what)
                {
                    found.push_back(what);
                }
            }

            return found;
        };
        const auto colon = layout.find(':');
        left  = side(layout.substr(0, colon));
        right = colon == std::string::npos ? std::vector<button_t>{} : side(layout.substr(colon + 1));
    }
};

static look_t look;

static void rounded_top(cairo_t *cr, double x, double y, double w, double h, double r)
{
    cairo_new_path(cr);
    cairo_move_to(cr, x, y + h);
    cairo_line_to(cr, x, y + r);
    cairo_arc(cr, x + r, y + r, r, M_PI, 1.5 * M_PI);
    cairo_arc(cr, x + w - r, y + r, r, 1.5 * M_PI, 2 * M_PI);
    cairo_line_to(cr, x + w, y + h);
    cairo_close_path(cr);
}

static void rounded(cairo_t *cr, double x, double y, double w, double h, double r)
{
    cairo_new_sub_path(cr);
    cairo_arc(cr, x + w - r, y + r, r, -M_PI / 2, 0);
    cairo_arc(cr, x + w - r, y + h - r, r, 0, M_PI / 2);
    cairo_arc(cr, x + r, y + h - r, r, M_PI / 2, M_PI);
    cairo_arc(cr, x + r, y + r, r, M_PI, 1.5 * M_PI);
    cairo_close_path(cr);
}

/** What GTK does with box-shadow: a window's shape, blurred, not below the
 * window itself. One picture for windows of any size: the middle of each side
 * is stretched. */
class shadow_t
{
    struct layer_t
    {
        double y, blur, spread, alpha;
    };

    std::map<std::pair<int, bool>, wf::owned_texture_t> made;

    static void blur(std::vector<float>& a, int n, double sigma)
    {
        const int r = std::ceil(3 * sigma);
        if (r < 1)
        {
            return;
        }

        std::vector<float> k(2 * r + 1), line(n);
        float sum = 0;
        for (int i = -r; i <= r; i++)
        {
            sum += k[i + r] = std::exp(-i * i / (2 * sigma * sigma));
        }

        for (int pass = 0; pass < 2; pass++)
        {
            const int step = pass ? n : 1, row = pass ? 1 : n;
            for (int y = 0; y < n; y++)
            {
                for (int x = 0; x < n; x++)
                {
                    line[x] = a[y * row + x * step];
                }

                for (int x = 0; x < n; x++)
                {
                    float v = 0;
                    for (int i = std::max(-r, -x); i <= std::min(r, n - 1 - x); i++)
                    {
                        v += line[x + i] * k[i + r];
                    }

                    a[y * row + x * step] = v / sum;
                }
            }
        }
    }

    /** The shape of the window, drawn `grow` larger and `down` lower. */
    static std::vector<float> shape(int n, double scale, double grow, double down)
    {
        auto surface = cairo_image_surface_create(CAIRO_FORMAT_A8, n, n);
        auto cr = cairo_create(surface);
        cairo_scale(cr, scale, scale);
        const double side = n / scale - 2 * OUT + 2 * grow;
        rounded_top(cr, OUT - grow, OUT - grow + down, side, side, RADIUS + grow);
        cairo_fill(cr);
        cairo_surface_flush(surface);
        std::vector<float> a(n * n);
        const auto data = cairo_image_surface_get_data(surface);
        const int stride = cairo_image_surface_get_stride(surface);
        for (int y = 0; y < n; y++)
        {
            for (int x = 0; x < n; x++)
            {
                a[y * n + x] = data[y * stride + x] / 255.0f;
            }
        }

        cairo_destroy(cr);
        cairo_surface_destroy(surface);
        return a;
    }

  public:
    const wf::owned_texture_t& get(double scale, bool active)
    {
        // drawn a bit coarser or finer is not seen: not one for each step of an animation
        const int s = std::clamp(int(std::ceil(scale)), 1, 3);
        auto& tex   = made[{s, active}];
        if (tex.get_texture())
        {
            return tex;
        }

        // as in SplashAdwaita's _window.scss
        const std::vector<layer_t> layers = active ?
            std::vector<layer_t>{{2, 8, 1, .12}, {6, 22, 6, .13}, {12, 32, 10, .10}, {0, 0, 1, .10}} :
            std::vector<layer_t>{{1, 3, 3, .09}, {2, 14, 5, .05}, {4, 28, 12, .03}, {0, 0, 1, .06}};
        const int n = std::lround((2 * (OUT + IN) + 2) * s);
        std::vector<float> all(n * n, 0);
        for (auto& l : layers)
        {
            auto a = shape(n, s, l.spread, l.y);
            blur(a, n, l.blur / 2 * s);
            for (size_t i = 0; i < all.size(); i++)
            {
                all[i] += (1 - all[i]) * a[i] * l.alpha;
            }
        }

        const auto window = shape(n, s, 0, 0);
        auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, n, n);
        cairo_surface_flush(surface);
        const auto data = cairo_image_surface_get_data(surface);
        const int stride = cairo_image_surface_get_stride(surface);
        for (int y = 0; y < n; y++)
        {
            auto row = reinterpret_cast<uint32_t*>(data + y * stride);
            for (int x = 0; x < n; x++)
            {
                row[x] = uint32_t(std::lround(all[y * n + x] * (1 - window[y * n + x]) * 255)) << 24;
            }
        }

        cairo_surface_mark_dirty(surface);
        tex = wf::owned_texture_t{surface};
        cairo_surface_destroy(surface);
        return tex;
    }

    /** Around `box`. */
    void draw(const wf::scene::render_instruction_t& data, wf::geometry_t box, bool active)
    {
        auto tex = get(data.target.scale, active).get_texture();
        if (!tex)
        {
            return;
        }

        const double size = 2 * (OUT + IN) + 2, s = tex->get_width() / size;
        const double inx  = std::min(IN, std::floor(box.width / 2)), iny = std::min(IN, std::floor(box.height / 2));
        struct part_t
        {
            double from, length, to, wide;
        };
        auto parts = [=] (double at, double length, double in)
        {
            const double c = OUT + in;
            return std::vector<part_t>{{0, c, at - OUT, c}, {OUT + IN, 2, at + in, length - 2 * in},
                {size - c, c, at + length - in, c}};
        };
        for (auto& v : parts(box.y, box.height, iny))
        {
            for (auto& h : parts(box.x, box.width, inx))
            {
                if ((h.wide <= 0) || (v.wide <= 0))
                {
                    continue;
                }

                const wf::geometry_t to{h.to, v.to, h.wide, v.wide};
                if ((data.damage & to).empty())
                {
                    continue;
                }

                tex->set_source_box(wlr_fbox{h.from * s, v.from * s, h.length * s, v.length * s});
                data.pass->add_texture(tex, data.target, to, data.damage);
            }
        }
    }

    void clear()
    {
        made.clear();
    }
};

static shadow_t shadow;

class decoration_node_t : public wf::scene::node_t, public wf::pointer_interaction_t, public wf::touch_interaction_t
{
    std::weak_ptr<wf::toplevel_view_interface_t> _view;

    /** All that the picture of the title bar depends on. */
    struct face_t
    {
        double width = 0, scale = 0;
        std::string title;
        bool active = false, square = false, full = false, down = false;
        button_t over = NOTHING;
        std::vector<button_t> left, right;
        uint32_t version = 0;

        bool operator ==(const face_t& o) const
        {
            return std::tie(width, scale, title, active, square, full, down, over, left, right, version) ==
                   std::tie(o.width, o.scale, o.title, o.active, o.square, o.full, o.down, o.over, o.left, o.right,
                o.version);
        }
    };

    /** The last ones: a window can be on two monitors, or small in the overview too. */
    std::list<std::pair<face_t, wf::owned_texture_t>> faces;

    button_t over = NOTHING, pressed = NOTHING;
    /** The title bar is held, there. */
    bool held = false;
    wf::pointf_t held_at{0, 0}, pointer{-1, -1};
    int64_t last_press = 0;
    std::string cursor;

    static bool resizable(wayfire_toplevel_view view)
    {
        const auto min = view->toplevel()->get_min_size(), max = view->toplevel()->get_max_size();
        return !((min.width > 0) && (min.height > 0) && (min.width == max.width) && (min.height == max.height));
    }

    static std::vector<button_t> shown(wayfire_toplevel_view view, const std::vector<button_t>& of)
    {
        std::vector<button_t> all;
        for (auto b : of)
        {
            // a dialog goes with its window
            if (((b == MINIMIZE) && view->parent) || ((b == MAXIMIZE) && (view->parent || !resizable(view))))
            {
                continue;
            }

            all.push_back(b);
        }

        return all;
    }

    static bool filled(wayfire_toplevel_view view)
    {
        return view->toplevel()->current().tiled_edges == wf::TILED_EDGES_ALL;
    }

    static void icon(cairo_t *cr, button_t what, bool full)
    {
        // 16 x 16, the shapes of SplashIcons (and SplashAdwaita's of the menu)
        if (what == MINIMIZE)
        {
            rounded(cr, 4, 8, 8, 1, .5);
            cairo_fill(cr);
        } else if (what == CLOSE)
        {
            cairo_set_line_width(cr, 1);
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            cairo_move_to(cr, 4.465, 4.465);
            cairo_line_to(cr, 11.535, 11.535);
            cairo_move_to(cr, 11.535, 4.465);
            cairo_line_to(cr, 4.465, 11.535);
            cairo_stroke(cr);
        } else if (look.menu)
        {
            rounded(cr, 3, 4, 4, 8, 1);
            rounded(cr, 9, 4, 4, 3, 1);
            rounded(cr, 9, 9, 4, 3, 1);
            // square where they meet, as in the icon
            cairo_rectangle(cr, 5, 4, 2, 8);
            cairo_rectangle(cr, 9, 4, 2, 3);
            cairo_rectangle(cr, 9, 5.5, 4, 1.5);
            cairo_rectangle(cr, 9, 9, 2, 3);
            cairo_rectangle(cr, 9, 9, 4, 1.5);
            cairo_fill(cr);
        } else
        {
            cairo_set_line_width(cr, 1);
            if (full)
            {
                rounded(cr, 4.5, 6.5, 5, 5, 1.5);
                cairo_stroke(cr);
                cairo_push_group(cr);
                rounded(cr, 6.5, 4.5, 5, 5, 1.5);
                cairo_stroke(cr);
                cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
                rounded(cr, 4, 6, 6, 6, 2);
                cairo_fill(cr);
                cairo_pop_group_to_source(cr);
                cairo_paint_with_alpha(cr, .35);
            } else
            {
                rounded(cr, 4.5, 4.5, 7, 7, 1.5);
                cairo_stroke(cr);
            }
        }
    }

    static void write(cairo_t *cr, const face_t& f)
    {
        auto layout = pango_cairo_create_layout(cr);
        auto font   = pango_font_description_from_string(look.font.c_str());
        pango_font_description_set_weight(font, PANGO_WEIGHT_BOLD);
        pango_cairo_context_set_resolution(pango_layout_get_context(layout), 96);
        pango_layout_context_changed(layout);
        pango_layout_set_font_description(layout, font);
        pango_layout_set_single_paragraph_mode(layout, true);
        pango_layout_set_ellipsize(layout, PANGO_ELLIPSIZE_END);
        pango_layout_set_text(layout, f.title.c_str(), f.title.size());
        auto side = [] (size_t n) { return n ? FIRST + (n - 1) * NEXT + NEXT / 2 : 0.0; };
        const double from = side(f.left.size()) + 12, to = f.width - side(f.right.size()) - 12;
        if (to > from)
        {
            pango_layout_set_width(layout, (to - from) * PANGO_SCALE);
            PangoRectangle text;
            pango_layout_get_extents(layout, nullptr, &text);
            const double w = double(text.width) / PANGO_SCALE, h = double(text.height) / PANGO_SCALE;
            // in the middle of the window, unless buttons are there
            const double x = std::clamp((f.width - w) / 2, from, std::max(from, to - w));
            cairo_move_to(cr, std::round(x) - double(text.x) / PANGO_SCALE, std::round((BAR - h) / 2));
            pango_cairo_show_layout(cr, layout);
        }

        pango_font_description_free(font);
        g_object_unref(layout);
    }

    static wf::owned_texture_t draw(const face_t& f)
    {
        auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, std::max(1.0, std::ceil(f.width * f.scale)),
            std::ceil(BAR * f.scale));
        auto cr = cairo_create(surface);
        cairo_scale(cr, cairo_image_surface_get_width(surface) / f.width,
            cairo_image_surface_get_height(surface) / BAR);
        const double r = f.square ? 0 : std::min(RADIUS, f.width / 2);
        rounded_top(cr, 0, 0, f.width, BAR, r);
        cairo_clip(cr);

        // headerbar_bg_color, and window_bg_color without the focus
        const uint32_t back = look.dark ? (f.active ? 0x27272b : 0x1e1e21) : (f.active ? 0xffffff : 0xf7f7f8);
        cairo_set_source_rgb(cr, (back >> 16) / 255.0, (back >> 8 & 255) / 255.0, (back & 255) / 255.0);
        cairo_paint(cr);
        // the line below it
        look.dark ? cairo_set_source_rgba(cr, 5 / 255.0, 7 / 255.0, 13 / 255.0, .36) :
            cairo_set_source_rgba(cr, 13 / 255.0, 20 / 255.0, 36 / 255.0, .12);
        cairo_rectangle(cr, 0, BAR - 1, f.width, 1);
        cairo_fill(cr);
        if (!f.square)
        {
            // window_outline_color; the sides go on down along the window
            rounded_top(cr, .5, .5, f.width - 1, BAR + 1, r - .5);
            cairo_set_source_rgba(cr, 1, 1, 1, .07);
            cairo_set_line_width(cr, 1);
            cairo_stroke(cr);
        }

        const double strength = (look.dark ? 1.0 : .8) * (f.active ? 1 : .5), ink = look.dark ? 1 : 0;
        cairo_set_source_rgba(cr, ink, ink, ink, strength);
        write(cr, f);
        auto buttons = [&] (const std::vector<button_t>& all, bool right)
        {
            for (size_t i = 0; i < all.size(); i++)
            {
                const auto what = right ? all[all.size() - 1 - i] : all[i];
                const double x  = right ? f.width - FIRST - i * NEXT : FIRST + i * NEXT;
                const double fill = f.over != what ? .10 : f.down ? .30 : .15;
                cairo_new_path(cr);
                cairo_arc(cr, x, BAR / 2 - .5, CIRCLE, 0, 2 * M_PI);
                cairo_set_source_rgba(cr, ink, ink, ink, strength * fill);
                cairo_fill(cr);
                cairo_save(cr);
                cairo_translate(cr, x - 8, BAR / 2 - 8.5);
                cairo_set_source_rgba(cr, ink, ink, ink, strength);
                icon(cr, what, f.full);
                cairo_restore(cr);
            }
        };
        buttons(f.left, false);
        buttons(f.right, true);

        cairo_destroy(cr);
        cairo_surface_flush(surface);
        wf::owned_texture_t tex{surface};
        cairo_surface_destroy(surface);
        return tex;
    }

    button_t button_at(wayfire_toplevel_view view, wf::pointf_t at) const
    {
        if ((at.y < 0) || (at.y >= BAR) || (at.x < 0) || (at.x >= size.width))
        {
            return NOTHING;
        }

        auto in = [] (const std::vector<button_t>& all, double x, bool right)
        {
            // the corner of the screen is the button too
            const double i = std::max(0.0, std::floor((x - FIRST + NEXT / 2) / NEXT));
            return i >= all.size() ? NOTHING : all[right ? all.size() - 1 - size_t(i) : size_t(i)];
        };
        const auto found = in(shown(view, look.right), size.width - at.x, true);
        return found ? found : in(shown(view, look.left), at.x, false);
    }

    /** The edges that a point outside of the window resizes. */
    uint32_t edges_at(wf::pointf_t at) const
    {
        if ((at.x >= 0) && (at.y >= 0) && (at.x < size.width) && (at.y < size.height))
        {
            return 0;
        }

        uint32_t edges = 0;
        edges |= at.x < CORNER ? WLR_EDGE_LEFT : at.x >= size.width - CORNER ? WLR_EDGE_RIGHT : 0;
        edges |= at.y < CORNER ? WLR_EDGE_TOP : at.y >= size.height - CORNER ? WLR_EDGE_BOTTOM : 0;
        return edges;
    }

    bool grips(wayfire_toplevel_view view) const
    {
        return !view->toplevel()->current().tiled_edges && resizable(view);
    }

    void show_cursor(const std::string& name)
    {
        // others change it too, but not while the mouse is here
        if (cursor != name)
        {
            cursor = name;
            wf::get_core().set_cursor(name);
        }
    }

    void set_over(button_t now)
    {
        if (over != now)
        {
            over = now;
            damage_bar();
        }
    }

    /** `at`: from the app's own corner, below the title bar. */
    void moved(wf::pointf_t at_app)
    {
        const wf::pointf_t local{at_app.x, at_app.y + BAR};
        auto view = _view.lock();
        if (!view)
        {
            return;
        }

        pointer = local;
        const auto edges = grips(view) ? edges_at(local) : 0;
        show_cursor(edges ? wlr_xcursor_get_resize_name(wlr_edges(edges)) : "default");
        const auto at = button_at(view, local);
        // a held button only shows itself
        set_over(held || (pressed && (at != pressed)) ? NOTHING : at);
        if (held && (std::hypot(local.x - held_at.x, local.y - held_at.y) > DRAG))
        {
            held = false;
            last_press = 0;
            wf::get_core().default_wm->move_request(view);
        }
    }

    void press()
    {
        auto view = _view.lock();
        if (!view)
        {
            return;
        }

        const auto edges = grips(view) ? edges_at(pointer) : 0;
        if (edges)
        {
            wf::get_core().default_wm->resize_request(view, edges);
            return;
        }

        pressed = button_at(view, pointer);
        if (pressed)
        {
            set_over(pressed);
            damage_bar();
            return;
        }

        const auto now = wf::get_current_time();
        const bool twice = (now - last_press < DOUBLE_MS) &&
            (std::hypot(pointer.x - held_at.x, pointer.y - held_at.y) <= 2 * DRAG);
        held_at    = pointer;
        last_press = twice ? 0 : now;
        held = !twice;
        if (twice && resizable(view) && !view->parent)
        {
            maximize(view);
        }
    }

    void release()
    {
        auto view = _view.lock();
        const auto was = pressed;
        pressed = NOTHING;
        held    = false;
        if (!view || !was)
        {
            return;
        }

        damage_bar();
        if (button_at(view, pointer) != was)
        {
            // a changed mind
            moved({pointer.x, pointer.y - BAR});
            return;
        }

        if (was == CLOSE)
        {
            view->close();
        } else if (was == MINIMIZE)
        {
            wf::get_core().default_wm->minimize_request(view, true);
        } else
        {
            // splash-windows opens its menu instead, if that was chosen
            maximize(view);
        }
    }

    static void maximize(wayfire_toplevel_view view)
    {
        const bool full = view->pending_tiled_edges() == wf::TILED_EDGES_ALL;
        wf::get_core().default_wm->tile_request(view, full ? 0 : wf::TILED_EDGES_ALL);
    }

    void menu(wf::pointf_t at)
    {
        auto view = _view.lock();
        if (view && (pointer.y >= 0) && (pointer.y < BAR) && !button_at(view, pointer))
        {
            window_menu_signal ev;
            ev.view = view;
            ev.at   = at;
            wf::get_core().emit(&ev);
        }
    }

  public:
    wf::dimensions_t size{0, 0};
    bool hidden = false;

    decoration_node_t(wayfire_toplevel_view view) : node_t(false), _view(view->weak_from_this())
    {}

    std::string stringify() const override
    {
        return "splash-decoration " + stringify_flags();
    }

    /** With the shadow. */
    wf::geometry_t get_bounding_box() override
    {
        auto view = _view.lock();
        if (hidden || !view)
        {
            return {0, 0, 0, 0};
        }

        const double out = view->toplevel()->current().tiled_edges ? 0 : OUT;
        return {-out, -BAR - out, size.width + 2 * out, size.height + 2 * out};
    }

    void damage_all()
    {
        wf::scene::damage_node(shared_from_this(), get_bounding_box());
    }

    void damage_bar()
    {
        if (!hidden)
        {
            wf::scene::damage_node(shared_from_this(), wf::geometry_t{0, -BAR, double(size.width), BAR});
        }
    }

    void render(const wf::scene::render_instruction_t& data)
    {
        auto view = _view.lock();
        if (!view || hidden || (size.width <= 0) || (size.height <= 0))
        {
            return;
        }

        const wf::geometry_t window{0, -BAR, double(size.width), double(size.height)};
        const bool tiled = view->toplevel()->current().tiled_edges;
        if (!tiled)
        {
            shadow.draw(data, window, view->activated);
            // the hairline of the title bar, on along the window; colors are premultiplied
            const wf::color_t line{.07, .07, .07, .07};
            const double h = window.height - BAR;
            data.pass->add_rect(line, data.target, wf::geometry_t{0, 0, 1, h}, data.damage);
            data.pass->add_rect(line, data.target, wf::geometry_t{window.width - 1, 0, 1, h}, data.damage);
            data.pass->add_rect(line, data.target, wf::geometry_t{1, h - 1, window.width - 2, 1}, data.damage);
        }

        const wf::geometry_t bar{0, -BAR, window.width, BAR};
        if ((data.damage & bar).empty())
        {
            return;
        }

        face_t f;
        f.width  = window.width;
        f.scale  = std::clamp<double>(data.target.scale, .25, 4);
        f.title  = view->get_title();
        f.active = view->activated;
        f.square = tiled;
        f.full   = filled(view);
        f.over   = over;
        f.down   = over && (pressed == over);
        f.left   = shown(view, look.left);
        f.right  = shown(view, look.right);
        f.version = look.version;
        auto found = std::find_if(faces.begin(), faces.end(), [&] (auto& p) { return p.first == f; });
        if (found == faces.end())
        {
            auto tex = draw(f);
            faces.emplace_front(std::move(f), std::move(tex));
            if (faces.size() > 3)
            {
                faces.pop_back();
            }

            found = faces.begin();
        } else
        {
            faces.splice(faces.begin(), faces, found);
        }

        if (auto tex = found->second.get_texture())
        {
            data.pass->add_texture(tex, data.target, bar, data.damage);
        }
    }

    std::optional<wf::scene::input_node_t> find_node_at(const wf::pointf_t& at) override
    {
        auto view = _view.lock();
        if (hidden || !view || !view->is_mapped())
        {
            return {};
        }

        const wf::pointf_t local{at.x, at.y + BAR};
        const double out  = grips(view) ? GRIP : 0;
        const bool around = (local.x >= -out) && (local.y >= -out) && (local.x < size.width + out) &&
            (local.y < size.height + out);
        const bool app = (local.x >= 0) && (local.x < size.width) && (local.y >= BAR) && (local.y < size.height);
        if (!around || app)
        {
            return {};
        }

        return wf::scene::input_node_t{.node = this, .local_coords = at};
    }

    wf::pointer_interaction_t& pointer_interaction() override
    {
        return *this;
    }

    wf::touch_interaction_t& touch_interaction() override
    {
        return *this;
    }

    void handle_pointer_enter(wf::pointf_t at) override
    {
        cursor = "";
        moved(at);
    }

    void handle_pointer_leave() override
    {
        cursor  = "";
        held    = false;
        pressed = NOTHING;
        set_over(NOTHING);
    }

    void handle_pointer_motion(wf::pointf_t at, uint32_t) override
    {
        moved(at);
    }

    void handle_pointer_button(const wlr_pointer_button_event& ev) override
    {
        const bool down = ev.state == WL_POINTER_BUTTON_STATE_PRESSED;
        if (ev.button == BTN_LEFT)
        {
            down ? press() : release();
        } else if ((ev.button == BTN_RIGHT) && down)
        {
            menu(wf::get_core().get_cursor_position());
        }
    }

    void handle_touch_down(uint32_t, int finger, wf::pointf_t at) override
    {
        if (finger == 0)
        {
            pointer = {at.x, at.y + BAR};
            press();
        }
    }

    void handle_touch_motion(uint32_t, int finger, wf::pointf_t at) override
    {
        if (finger == 0)
        {
            const auto was = cursor;
            cursor = "default";
            moved(at);
            cursor = was;
        }
    }

    void handle_touch_up(uint32_t, int finger, wf::pointf_t) override
    {
        if (finger == 0)
        {
            release();
            set_over(NOTHING);
        }
    }

    class instance_t : public wf::scene::render_instance_t
    {
        std::shared_ptr<decoration_node_t> self;
        wf::scene::damage_callback push_damage;
        wf::signal::connection_t<wf::scene::node_damage_signal> on_damage = [=] (wf::scene::node_damage_signal *ev)
        {
            push_damage(ev->region);
        };

      public:
        instance_t(decoration_node_t *node, wf::scene::damage_callback push) : push_damage(push)
        {
            self = std::dynamic_pointer_cast<decoration_node_t>(node->shared_from_this());
            self->connect(&on_damage);
        }

        void schedule_instructions(std::vector<wf::scene::render_instruction_t>& instructions,
            const wf::render_target_t& target, wf::regionf_t& damage) override
        {
            wf::regionf_t ours = damage & self->get_bounding_box();
            if (!ours.empty())
            {
                instructions.push_back(wf::scene::render_instruction_t{
                    .instance = this,
                    .target   = target,
                    .damage   = std::move(ours),
                });
            }
        }

        void render(const wf::scene::render_instruction_t& data) override
        {
            self->render(data);
        }
    };

    void gen_render_instances(std::vector<wf::scene::render_instance_uptr>& instances,
        wf::scene::damage_callback push_damage, wf::output_t*) override
    {
        instances.push_back(std::make_unique<instance_t>(this, push_damage));
    }
};

/** With a window for as long as it has a title bar of ours. */
class decorator_t : public wf::custom_data_t
{
    wayfire_toplevel_view view;
    std::shared_ptr<decoration_node_t> node;

    wf::signal::connection_t<wf::view_activated_state_signal> on_activated = [=] (auto) { node->damage_all(); };
    wf::signal::connection_t<wf::view_title_changed_signal> on_title = [=] (auto) { node->damage_bar(); };
    wf::signal::connection_t<wf::view_geometry_changed_signal> on_geometry = [=] (auto) { update(); };
    wf::signal::connection_t<wf::view_tiled_signal> on_tiled = [=] (auto) { update(); };
    wf::signal::connection_t<wf::view_fullscreen_signal> on_fullscreen = [=] (auto) { update(); };

    void update()
    {
        // what it covered: with the shadow, that it may just have lost
        const wf::geometry_t most{-OUT, -BAR - OUT, node->size.width + 2 * OUT, node->size.height + 2 * OUT};
        wf::scene::damage_node(node, most);
        node->hidden = view->toplevel()->current().fullscreen;
        node->size   = wf::dimensions(view->get_geometry());
        node->damage_all();
    }

  public:
    decorator_t(wayfire_toplevel_view v) : view(v)
    {
        node = std::make_shared<decoration_node_t>(view);
        node->size = wf::dimensions(view->get_pending_geometry());
        // over the window: its hairline
        wf::scene::add_front(view->get_surface_root_node(), node);
        view->connect(&on_activated);
        view->connect(&on_title);
        view->connect(&on_geometry);
        view->connect(&on_tiled);
        view->connect(&on_fullscreen);
    }

    ~decorator_t()
    {
        wf::scene::remove_child(node);
    }

    void redraw()
    {
        node->damage_all();
    }

    static wf::decoration_margins_t margins(const wf::toplevel_state_t& state)
    {
        return {.left = 0, .right = 0, .bottom = 0, .top = state.fullscreen ? 0 : BAR};
    }
};

class splash_decoration_t : public wf::plugin_interface_t
{
    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;

    static void decorate(wayfire_toplevel_view view)
    {
        auto toplevel = view->toplevel();
        auto& pending = toplevel->pending();
        toplevel->store_data(std::make_unique<decorator_t>(view));
        pending.margins = decorator_t::margins(pending);
        if (!pending.fullscreen && !pending.tiled_edges)
        {
            pending.geometry = wf::expand_geometry_by_margins(pending.geometry, pending.margins);
            if (view->get_output())
            {
                pending.geometry = wf::clamp(pending.geometry, view->get_output()->workarea->get_workarea());
            }
        }
    }

    static void undecorate(wayfire_toplevel_view view)
    {
        auto& pending = view->toplevel()->pending();
        view->damage();
        view->toplevel()->erase_data<decorator_t>();
        if (!pending.fullscreen && !pending.tiled_edges)
        {
            pending.geometry = wf::shrink_geometry_by_margins(pending.geometry, pending.margins);
        }

        pending.margins = {0, 0, 0, 0};
    }

    static void update(wayfire_view any)
    {
        auto view = wf::toplevel_cast(any);
        if (view && (view->should_be_decorated() != view->toplevel()->has_data<decorator_t>()))
        {
            view->should_be_decorated() ? decorate(view) : undecorate(view);
            wf::get_core().tx_manager->schedule_object(view->toplevel());
        }
    }

    wf::signal::connection_t<wf::view_decoration_state_updated_signal> on_changed =
        [=] (wf::view_decoration_state_updated_signal *ev) { update(ev->view); };

    wf::signal::connection_t<wf::txn::new_transaction_signal> on_transaction =
        [=] (wf::txn::new_transaction_signal *ev)
    {
        for (const auto& object : ev->tx->get_objects())
        {
            auto toplevel = std::dynamic_pointer_cast<wf::toplevel_t>(object);
            if (!toplevel)
            {
                continue;
            }

            if (toplevel->has_data<decorator_t>())
            {
                // from or to fullscreen
                toplevel->pending().margins = decorator_t::margins(toplevel->pending());
            } else if (!toplevel->current().mapped && toplevel->pending().mapped)
            {
                auto view = wf::find_view_for_toplevel(toplevel);
                if (view && view->should_be_decorated())
                {
                    decorate(view);
                }
            }
        }
    };

    wf::ipc::method_callback ipc_look = [=] (const wf::json_t& data) -> wf::json_t
    {
        look.dark = wf::ipc::json_get_optional_bool(data, "dark").value_or(look.dark);
        look.menu = wf::ipc::json_get_optional_bool(data, "menu").value_or(look.menu);
        look.font = wf::ipc::json_get_optional_string(data, "font").value_or(look.font);
        if (auto buttons = wf::ipc::json_get_optional_string(data, "buttons"))
        {
            look.set_buttons(*buttons);
        }

        look.version++;
        for (auto& any : wf::get_core().get_all_views())
        {
            auto view = wf::toplevel_cast(any);
            if (auto deco = view ? view->toplevel()->get_data<decorator_t>() : nullptr)
            {
                deco->redraw();
            }
        }

        return wf::ipc::json_ok();
    };

  public:
    void init() override
    {
        wf::get_core().connect(&on_changed);
        wf::get_core().tx_manager->connect(&on_transaction);
        ipc_repo->register_method("splash-decoration/look", ipc_look);
        for (auto& view : wf::get_core().get_all_views())
        {
            update(view);
        }
    }

    void fini() override
    {
        ipc_repo->unregister_method("splash-decoration/look");
        for (auto& any : wf::get_core().get_all_views())
        {
            auto view = wf::toplevel_cast(any);
            if (view && view->toplevel()->has_data<decorator_t>())
            {
                undecorate(view);
                wf::get_core().tx_manager->schedule_object(view->toplevel());
            }
        }

        shadow.clear();
    }
};
}

DECLARE_WAYFIRE_PLUGIN(splash::splash_decoration_t);
