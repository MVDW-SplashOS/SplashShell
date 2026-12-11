/*
 * splash-overview - the SplashOS (GNOME-style) Activities overview for Wayfire.
 *
 * The workspaces are shown as a horizontal strip of rounded cards on a dark
 * backdrop: the current workspace's card in the middle (its windows spread
 * out inside it), the neighbours peeking in from the sides. Clicking a
 * window picks it, clicking a neighbour slides to it, dragging a window onto
 * another card moves it there, clicking empty space closes the overview.
 *
 * Workspaces are dynamic like GNOME's: the ones in use plus exactly one
 * empty one at the end; an empty workspace in the middle is removed.
 *
 * The plugin renders below the TOP and OVERLAY layers and grabs input only
 * up to the WORKSPACE layer, so the shell's top bar, search field and dash
 * (layer-shell surfaces of splash-shell) stay on top and interactive. The
 * cards use their own workspace streams that render only the BACKGROUND,
 * BOTTOM and WORKSPACE layers - Wayfire's own streams would also paint the
 * shell's panels into every card.
 *
 * IPC (for splash-shell):
 *   splash-overview/open, /close, /toggle   ({} or {"output-id": N})
 *   splash-overview/info                    -> {active, current, count}
 *   splash-overview/set-layout              {x, y, width, height, gap, radius}
 *       the current card in output-local coordinates (the shell positions
 *       its search field and dash around it)
 * The activation state is visible through ipc-rules'
 * plugin-activation-state-changed event (plugin "splash-overview").
 */

#include <wayfire/plugin.hpp>
#include <wayfire/per-output-plugin.hpp>
#include <wayfire/output.hpp>
#include <wayfire/core.hpp>
#include <wayfire/seat.hpp>
#include <wayfire/view.hpp>
#include <wayfire/toplevel-view.hpp>
#include <wayfire/window-manager.hpp>
#include <wayfire/workspace-set.hpp>
#include <wayfire/render-manager.hpp>
#include <wayfire/scene.hpp>
#include <wayfire/scene-render.hpp>
#include <wayfire/scene-operations.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/view-transform.hpp>
#include <wayfire/util.hpp>
#include <wayfire/util/log.hpp>
#include <wayfire/plugins/common/input-grab.hpp>
#include <wayfire/plugins/common/util.hpp>
#include <wayfire/plugins/common/cairo-util.hpp>
#include <wayfire/plugins/common/move-drag-interface.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>

#include <linux/input-event-codes.h>
#include <cairo.h>
#include <chrono>
#include <cmath>
#include <map>
#include <memory>

namespace splash
{
static const std::string TRANSFORMER_NAME = "splash-overview";
static constexpr int MAX_WORKSPACES = 16;

/* ---- shared layout (set by the shell over IPC) ------------------------ */

struct layout_t
{
    bool from_shell = false;
    wf::geometry_t card = {0, 0, 0, 0}; // output-local
    int gap    = 28;
    int radius = 20;
};

static layout_t& shared_layout()
{
    static layout_t layout;
    return layout;
}

/* GNOME 47 proportions when the shell has not sent its layout. */
static wf::geometry_t default_card(wf::dimensions_t screen)
{
    int top    = 32 + 18 + 36 + 24;
    int bottom = screen.height - (14 + 80 + 28);
    int h = std::max(100, std::min(int(screen.height * 0.69), bottom - top));
    int w = int(1.0 * h * screen.width / std::max(1, screen.height));
    return {(screen.width - w) / 2, top, w, h};
}

static double ease_out_cubic(double t)
{
    t = std::clamp(t, 0.0, 1.0);
    return 1.0 - std::pow(1.0 - t, 3.0);
}

template<class T>
static T lerp(T a, T b, double t)
{
    return a + (b - a) * t;
}

static wf::geometry_t lerp_geometry(wf::geometry_t a, wf::geometry_t b, double t)
{
    return {
        (int)std::round(lerp<double>(a.x, b.x, t)),
        (int)std::round(lerp<double>(a.y, b.y, t)),
        (int)std::round(lerp<double>(a.width, b.width, t)),
        (int)std::round(lerp<double>(a.height, b.height, t)),
    };
}

/* ---- a workspace stream without the shell's panels -------------------- */

/* Renders one workspace like wf::workspace_stream_node_t, but only the
 * BACKGROUND, BOTTOM and WORKSPACE layers. */
class card_stream_node_t : public wf::scene::node_t
{
    class instance_t : public wf::scene::render_instance_t
    {
        card_stream_node_t *self;
        std::vector<wf::scene::render_instance_uptr> instances;
        std::vector<bool> is_desktop_environment;

        wf::point_t get_offset()
        {
            auto g   = self->output->get_relative_geometry();
            auto cws = self->output->wset()->get_current_workspace();
            return {(self->ws.x - cws.x) * g.width, (self->ws.y - cws.y) * g.height};
        }

      public:
        instance_t(card_stream_node_t *self, wf::scene::damage_callback push_damage)
        {
            this->self = self;
            auto translated = [this, push_damage] (wf::region_t damage)
            {
                damage += -get_offset();
                push_damage(damage);
            };

            for (auto layer : {wf::scene::layer::BACKGROUND, wf::scene::layer::BOTTOM,
                wf::scene::layer::WORKSPACE})
            {
                auto onode = self->output->node_for_layer(layer);
                if (!onode || !onode->is_enabled())
                {
                    continue;
                }

                for (auto& ch : onode->get_children())
                {
                    if (!ch->is_enabled())
                    {
                        continue;
                    }

                    auto view = wf::node_to_view(ch);
                    const bool is_de = view && (view->role == wf::VIEW_ROLE_DESKTOP_ENVIRONMENT);
                    size_t before    = instances.size();
                    ch->gen_render_instances(instances, is_de ? push_damage : translated,
                        self->output);
                    for (size_t i = before; i < instances.size(); i++)
                    {
                        is_desktop_environment.push_back(is_de);
                    }
                }
            }
        }

        void schedule_instructions(std::vector<wf::scene::render_instruction_t>& instructions,
            const wf::render_target_t& target, wf::region_t& damage) override
        {
            auto bbox = self->get_bounding_box();
            auto our_damage = damage & bbox;
            if (our_damage.empty())
            {
                return;
            }

            auto offset = get_offset();
            wf::render_target_t subtarget = target.translated(offset);
            our_damage += offset;
            for (size_t i = 0; i < instances.size(); i++)
            {
                if (is_desktop_environment[i])
                {
                    // backgrounds/panels: always at the current position
                    our_damage -= offset;
                    instances[i]->schedule_instructions(instructions, target, our_damage);
                    our_damage += offset;
                } else
                {
                    instances[i]->schedule_instructions(instructions, subtarget, our_damage);
                }
            }

            our_damage += -offset;
            damage ^= bbox;
            instructions.push_back(wf::scene::render_instruction_t{
                    .instance = this,
                    .target   = target,
                    .damage   = our_damage,
                });
        }

        void render(const wf::scene::render_instruction_t& data) override
        {
            data.pass->clear(data.damage, {0, 0, 0, 1});
        }

        void presentation_feedback(wf::output_t *output) override
        {
            for (auto& ch : instances)
            {
                ch->presentation_feedback(output);
            }
        }

        void compute_visibility(wf::output_t *output, wf::region_t& visible) override
        {
            wf::scene::compute_visibility_from_list(instances, output, visible, -get_offset());
        }
    };

  public:
    wf::output_t *output;
    wf::point_t ws;

    card_stream_node_t(wf::output_t *output, wf::point_t ws) : node_t(false), output(output), ws(ws)
    {}

    void gen_render_instances(std::vector<wf::scene::render_instance_uptr>& instances,
        wf::scene::damage_callback push_damage, wf::output_t*) override
    {
        instances.push_back(std::make_unique<instance_t>(this, push_damage));
    }

    wf::geometry_t get_bounding_box() override
    {
        return output->get_relative_geometry();
    }

    std::string stringify() const override
    {
        return "splash-overview card stream";
    }
};

/* ---- the strip of workspace cards ---------------------------------------- */

struct wall_state_t
{
    wf::geometry_t viewport; // wall coordinates shown on the output
    int gap_wall = 0;        // gap between workspaces, wall coordinates
    double progress = 0;     // 0 = desktop, 1 = overview (radius, dimming)
    double radius   = 20;    // card corner radius at progress 1 (output px)
    int current     = 0;
    wf::color_t background = {0.051, 0.078, 0.141, 1.0}; // #0d1424
    double neighbour_dim   = 0.80;
    /* resolution of the workspace buffers relative to the output: cards are
     * only ever shown at about the card scale, so rendering them larger
     * just costs time (a lot of it on software rendering) */
    double buffer_scale = 1.0;
};

class card_wall_node_t : public wf::scene::node_t
{
    class instance_t : public wf::scene::render_instance_t
    {
        std::shared_ptr<card_wall_node_t> self;
        std::vector<std::vector<wf::scene::render_instance_uptr>> instances;
        wf::scene::damage_callback push_damage;

        wf::signal::connection_t<wf::scene::node_damage_signal> on_wall_damage =
            [=] (wf::scene::node_damage_signal *ev)
        {
            push_damage(ev->region);
        };

      public:
        instance_t(card_wall_node_t *self, wf::scene::damage_callback push_damage)
        {
            this->self = std::dynamic_pointer_cast<card_wall_node_t>(self->shared_from_this());
            this->push_damage = push_damage;
            self->connect(&on_wall_damage);
            instances.resize(self->streams.size());
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                auto push_child = [=] (const wf::region_t& damage)
                {
                    self->buffer_damage[i] |= damage;
                    // the screen area of this card
                    wf::region_t screen;
                    for (auto& rect : damage)
                    {
                        auto box = wlr_box_from_pixman_box(rect) + wf::origin(self->ws_rect(i));
                        screen |= wf::scale_box(self->state->viewport, self->get_bounding_box(), box);
                    }

                    push_damage(screen);
                };
                self->streams[i]->gen_render_instances(instances[i], push_child, self->output);
            }
        }

        void schedule_instructions(std::vector<wf::scene::render_instruction_t>& instructions,
            const wf::render_target_t& target, wf::region_t& damage) override
        {
            // refresh the card buffers that are visible and damaged
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                auto r = self->ws_rect(i);
                if (!(self->state->viewport & r))
                {
                    continue;
                }

                wf::region_t visible_damage = self->buffer_damage[i];
                if (visible_damage.empty())
                {
                    continue;
                }

                wf::render_target_t aux{self->buffers[i]};
                aux.geometry = self->streams[i]->get_bounding_box();
                aux.scale    = self->output->handle->scale * self->state->buffer_scale;

                wf::render_pass_params_t params;
                params.instances = &instances[i];
                params.damage    = visible_damage;
                params.reference_output = self->output;
                params.target = aux;
                params.flags  = wf::RPASS_EMIT_SIGNALS;
                wf::render_pass_t::run(params);
                self->buffer_damage[i].clear();
            }

            instructions.push_back(wf::scene::render_instruction_t{
                    .instance = this,
                    .target   = target,
                    .damage   = damage & self->get_bounding_box(),
                });
            damage ^= self->get_bounding_box();
        }

        void render(const wf::scene::render_instruction_t& data) override
        {
            auto& st = *self->state;
            data.pass->clear(data.damage, st.background);

            auto out = wf::geometry_to_fbox(self->get_bounding_box());
            auto vp  = wf::geometry_to_fbox(st.viewport);
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                auto box = wf::geometry_to_fbox(self->ws_rect(i));
                auto geometry = wf::scale_fbox(vp, out, box);
                if ((geometry.x > out.x + out.width) || (geometry.x + geometry.width < out.x))
                {
                    continue;
                }

                auto tex = wf::texture_t{self->buffers[i].get_texture()};
                tex.filter_mode = WLR_SCALE_FILTER_BILINEAR;
                data.pass->add_texture(tex, data.target, geometry, data.damage);

                if ((int)i != st.current)
                {
                    double dim = lerp(1.0, st.neighbour_dim, st.progress);
                    data.pass->add_rect({0, 0, 0, 1.0 - dim}, data.target, geometry, data.damage);
                }

                self->add_corners(data, geometry, st.radius * st.progress);
            }
        }

        void compute_visibility(wf::output_t *output, wf::region_t&) override
        {
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                wf::region_t ws_region = self->streams[i]->get_bounding_box();
                for (auto& ch : instances[i])
                {
                    ch->compute_visibility(output, ws_region);
                }
            }
        }
    };

  public:
    wf::output_t *output;
    wall_state_t *state;
    std::vector<std::shared_ptr<card_stream_node_t>> streams;
    std::vector<wf::auxilliary_buffer_t> buffers;
    std::vector<wf::region_t> buffer_damage;

    /* corner mask: the backdrop colour with a transparent disc, 2r x 2r */
    std::unique_ptr<wf::owned_texture_t> corner_tex;
    int corner_tex_radius = 0;

    card_wall_node_t(wf::output_t *output, wall_state_t *state) : node_t(false), output(output),
        state(state)
    {
        int count = output->wset()->get_workspace_grid_size().width;
        buffers.resize(count);
        buffer_damage.resize(count);
        for (int i = 0; i < count; i++)
        {
            auto node = std::make_shared<card_stream_node_t>(output, wf::point_t{i, 0});
            streams.push_back(node);
            auto bbox = node->get_bounding_box();
            buffers[i].allocate(wf::dimensions(bbox), output->handle->scale * state->buffer_scale);
            buffer_damage[i] |= bbox;
        }
    }

    wf::geometry_t ws_rect(int i) const
    {
        auto size = output->get_screen_size();
        return {i * (size.width + state->gap_wall), 0, size.width, size.height};
    }

    void ensure_corner_texture(int radius)
    {
        if (corner_tex && (corner_tex_radius == radius))
        {
            return;
        }

        int size = std::max(2, radius * 2);
        auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, size, size);
        auto cr = cairo_create(surface);
        auto c  = state->background;
        cairo_set_source_rgba(cr, c.r, c.g, c.b, c.a);
        cairo_paint(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
        cairo_arc(cr, size / 2.0, size / 2.0, size / 2.0, 0, 2 * M_PI);
        cairo_fill(cr);
        cairo_destroy(cr);
        corner_tex = std::make_unique<wf::owned_texture_t>(surface);
        cairo_surface_destroy(surface);
        corner_tex_radius = radius;
    }

    /* Cover the card's four corners with quarter masks of radius r. */
    void add_corners(const wf::scene::render_instruction_t& data, wlr_fbox card, double r)
    {
        if (r < 0.5)
        {
            return;
        }

        int tex_r = std::max(4, (int)std::ceil(state->radius * output->handle->scale));
        ensure_corner_texture(tex_r);
        double q = tex_r; // quarter size in texture pixels
        struct corner
        {
            double sx, sy; // texture source origin
            double x, y;   // screen position
        };

        corner corners[] = {
            {0, 0, card.x, card.y},
            {q, 0, card.x + card.width - r, card.y},
            {0, q, card.x, card.y + card.height - r},
            {q, q, card.x + card.width - r, card.y + card.height - r},
        };
        for (auto& c : corners)
        {
            auto tex = corner_tex->get_texture();
            tex.source_box  = wlr_fbox{c.sx, c.sy, q, q};
            tex.filter_mode = WLR_SCALE_FILTER_BILINEAR;
            data.pass->add_texture(tex, data.target, wlr_fbox{c.x, c.y, r, r}, data.damage);
        }
    }

    /* Re-render every workspace buffer (new wall, new grid). */
    void damage_all()
    {
        for (size_t i = 0; i < streams.size(); i++)
        {
            buffer_damage[i] |= streams[i]->get_bounding_box();
        }

        damage_screen();
    }

    /* Re-composite the cards only (viewport/radius/dim changed): the
     * workspace buffers stay, they get damage from their own contents. */
    void damage_screen()
    {
        wf::scene::damage_node(shared_from_this(), get_bounding_box());
    }

    void gen_render_instances(std::vector<wf::scene::render_instance_uptr>& instances,
        wf::scene::damage_callback push_damage, wf::output_t *shown_on) override
    {
        if (shown_on == output)
        {
            instances.push_back(std::make_unique<instance_t>(this, push_damage));
        }
    }

    wf::geometry_t get_bounding_box() override
    {
        return output->get_layout_geometry();
    }

    std::string stringify() const override
    {
        return "splash-overview card wall";
    }
};

/* ---- window spreading ------------------------------------------------------ */

struct spread_t
{
    double scale = 1, tx = 0, ty = 0;
};

static spread_t lerp_spread(spread_t a, spread_t b, double t)
{
    return {lerp(a.scale, b.scale, t), lerp(a.tx, b.tx, t), lerp(a.ty, b.ty, t)};
}

/* GNOME-like spread: the windows in a grid inside `area`, each scaled down
 * (never up) to fit its cell, the grid shape chosen to keep them largest. */
static std::map<wayfire_toplevel_view, spread_t> compute_spread(
    std::vector<wayfire_toplevel_view> views, wf::geometry_t area)
{
    std::map<wayfire_toplevel_view, spread_t> result;
    const int n = views.size();
    if (n == 0)
    {
        return result;
    }

    std::sort(views.begin(), views.end(), [] (auto a, auto b)
    {
        auto ga = a->get_geometry(), gb = b->get_geometry();
        int ra = (ga.y + ga.height / 2) / 200, rb = (gb.y + gb.height / 2) / 200;
        return (ra != rb) ? (ra < rb) : (ga.x + ga.width / 2 < gb.x + gb.width / 2);
    });

    const double pad = 24;
    int best_cols   = 1;
    double best_sum = -1;
    for (int cols = 1; cols <= n; cols++)
    {
        int rows  = (n + cols - 1) / cols;
        double cw = 1.0 * area.width / cols, ch = 1.0 * area.height / rows;
        double sum = 0;
        for (auto& v : views)
        {
            auto b = wf::view_bounding_box_up_to(v, TRANSFORMER_NAME);
            double s = std::min({1.0, (cw - pad) / std::max(1, b.width),
                (ch - pad) / std::max(1, b.height)});
            sum += s * s * b.width * b.height;
        }

        if (sum > best_sum)
        {
            best_sum  = sum;
            best_cols = cols;
        }
    }

    int cols = best_cols, rows = (n + cols - 1) / cols;
    double cw = 1.0 * area.width / cols, ch = 1.0 * area.height / rows;
    for (int i = 0; i < n; i++)
    {
        int row = i / cols, col = i % cols;
        int in_row = (row == rows - 1) ? (n - row * cols) : cols;
        // center a short last row
        double x0 = area.x + (cols - in_row) * cw / 2.0;
        double cx = x0 + (col + 0.5) * cw;
        double cy = area.y + (row + 0.5) * ch;

        auto b = wf::view_bounding_box_up_to(views[i], TRANSFORMER_NAME);
        double s = std::min({1.0, (cw - pad) / std::max(1, b.width),
            (ch - pad) / std::max(1, b.height)});
        result[views[i]] = {s, cx - (b.x + b.width / 2.0), cy - (b.y + b.height / 2.0)};
    }

    return result;
}

/* ---- the per-output plugin --------------------------------------------------- */

class splash_overview_t : public wf::per_output_plugin_instance_t,
    public wf::pointer_interaction_t, public wf::touch_interaction_t
{
    wf::option_wrapper_t<int> duration_ms{"splash-overview/duration"};
    wf::option_wrapper_t<wf::color_t> background{"splash-overview/background"};
    wf::option_wrapper_t<double> neighbour_dim{"splash-overview/neighbour_dim"};

    wf::shared_data::ref_ptr_t<wf::move_drag::core_drag_t> drag_helper;
    std::unique_ptr<wf::input_grab_t> input_grab;
    std::shared_ptr<card_wall_node_t> wall_node;
    wall_state_t state;

    bool active  = false;
    bool closing = false;
    bool button_pressed = false;
    wf::pointf_t press_position;
    wayfire_toplevel_view focus_on_close = nullptr;

    // animation: viewport, progress and window spread go from *_from to *_to
    std::chrono::steady_clock::time_point anim_start;
    bool animating = false;
    wf::geometry_t vp_from, vp_to;
    double p_from = 0, p_to = 0;
    std::map<wayfire_toplevel_view, std::pair<spread_t, spread_t>> spread_anim;

    wf::wl_idle_call idle_normalize;

  public:
    wf::plugin_activation_data_t grab_interface = {
        .name = "splash-overview",
        .capabilities = wf::CAPABILITY_MANAGE_COMPOSITOR,
        .cancel = [=] () { finalize(); },
    };

    void init() override
    {
        input_grab = std::make_unique<wf::input_grab_t>("splash-overview", output, nullptr, this, this);
        drag_helper->connect(&on_drag_output_focus);
        drag_helper->connect(&on_drag_done);

        output->connect(&on_view_change_workspace);
        output->connect(&on_workspace_changed);
        wf::get_core().connect(&on_view_mapped);
        wf::get_core().connect(&on_view_unmapped);
        output->wset()->connect(&on_grid_changed);
        schedule_normalize();
    }

    void fini() override
    {
        if (active)
        {
            finalize();
        }

        idle_normalize.disconnect();
    }

    bool is_active() const
    {
        return active && !closing;
    }

    int current_ws() const
    {
        return output->wset()->get_current_workspace().x;
    }

    int ws_count() const
    {
        return output->wset()->get_workspace_grid_size().width;
    }

    /* ---- geometry ---------------------------------------------------------- */

    wf::geometry_t card_rect()
    {
        auto& l = shared_layout();
        if (l.from_shell && (l.card.width > 0))
        {
            return l.card;
        }

        return default_card(output->get_screen_size());
    }

    double card_scale()
    {
        return 1.0 * card_rect().width / std::max(1, output->get_screen_size().width);
    }

    int gap_wall()
    {
        return (int)std::round(shared_layout().gap / std::max(0.05, card_scale()));
    }

    wf::geometry_t ws_rect(int i)
    {
        auto size = output->get_screen_size();
        return {i * (size.width + gap_wall()), 0, size.width, size.height};
    }

    /* the viewport that shows workspace i in the card */
    wf::geometry_t card_viewport(int i)
    {
        auto c = card_rect();
        auto size = output->get_screen_size();
        double s  = card_scale();
        auto r    = ws_rect(i);
        return {
            (int)std::round(r.x - c.x / s),
            (int)std::round(r.y - c.y / s),
            (int)std::round(size.width / s),
            (int)std::round(size.height / s),
        };
    }

    /* output-local point -> wall coordinates */
    wf::pointf_t to_wall(wf::pointf_t p)
    {
        auto size = output->get_screen_size();
        auto vp   = state.viewport;
        return {vp.x + p.x * vp.width / size.width, vp.y + p.y * vp.height / size.height};
    }

    std::optional<int> workspace_at(wf::pointf_t local)
    {
        auto w = to_wall(local);
        for (int i = 0; i < ws_count(); i++)
        {
            auto r = ws_rect(i);
            if ((w.x >= r.x) && (w.x < r.x + r.width) && (w.y >= r.y) && (w.y < r.y + r.height))
            {
                return i;
            }
        }

        return std::nullopt;
    }

    /* output-local point -> coordinates of the current workspace */
    wf::pointf_t to_current_ws(wf::pointf_t local)
    {
        auto w = to_wall(local);
        auto r = ws_rect(current_ws());
        return {w.x - r.x, w.y - r.y};
    }

    std::vector<wayfire_toplevel_view> views_on(int ws)
    {
        std::vector<wayfire_toplevel_view> result;
        for (auto& v : output->wset()->get_views(wf::WSET_MAPPED_ONLY | wf::WSET_EXCLUDE_MINIMIZED))
        {
            if ((v->role == wf::VIEW_ROLE_TOPLEVEL) && !v->sticky &&
                (output->wset()->get_view_main_workspace(v).x == ws))
            {
                result.push_back(v);
            }
        }

        return result;
    }

    std::map<wayfire_toplevel_view, spread_t> spread_targets()
    {
        auto size = output->get_screen_size();
        wf::geometry_t area = {
            (int)(size.width * 0.04), (int)(size.height * 0.05),
            (int)(size.width * 0.92), (int)(size.height * 0.90),
        };
        return compute_spread(views_on(current_ws()), area);
    }

    /* ---- transformers ---------------------------------------------------- */

    void set_spread(wayfire_toplevel_view view, spread_t s)
    {
        auto tnode = view->get_transformed_node();
        auto tr    = tnode->get_transformer<wf::scene::view_2d_transformer_t>(TRANSFORMER_NAME);
        if (!tr)
        {
            tr = std::make_shared<wf::scene::view_2d_transformer_t>(view);
            tnode->add_transformer(tr, wf::TRANSFORMER_2D + 2, TRANSFORMER_NAME);
        }

        tnode->begin_transform_update();
        tr->scale_x = tr->scale_y = s.scale;
        tr->translation_x = s.tx;
        tr->translation_y = s.ty;
        tnode->end_transform_update();
    }

    spread_t current_spread(wayfire_toplevel_view view)
    {
        auto tr = view->get_transformed_node()->get_transformer<wf::scene::view_2d_transformer_t>(
            TRANSFORMER_NAME);
        if (!tr)
        {
            return {};
        }

        return {tr->scale_x, tr->translation_x, tr->translation_y};
    }

    void clear_spread(wayfire_toplevel_view view)
    {
        view->get_transformed_node()->rem_transformer(TRANSFORMER_NAME);
    }

    /* ---- activation --------------------------------------------------------- */

    bool open()
    {
        if (active && !closing)
        {
            return true;
        }

        if (!active)
        {
            if (!output->activate_plugin(&grab_interface))
            {
                return false;
            }

            active = true;
            input_grab->grab_input(wf::scene::layer::WORKSPACE);
            rebuild_wall();
            state.viewport = ws_rect(current_ws());
            state.progress = 0;
            output->render->add_effect(&pre_frame, wf::OUTPUT_EFFECT_PRE);
        }

        closing = false;
        focus_on_close = nullptr;
        start_animation(card_viewport(current_ws()), 1.0, spread_targets());
        return true;
    }

    void close(wayfire_toplevel_view focus = nullptr)
    {
        if (!active || closing)
        {
            return;
        }

        closing = true;
        focus_on_close = focus;
        std::map<wayfire_toplevel_view, spread_t> none;
        start_animation(ws_rect(current_ws()), 0.0, none);
    }

    void toggle()
    {
        if (is_active())
        {
            close();
        } else
        {
            open();
        }
    }

    /* animate from the current state to the given viewport/progress/spread */
    void start_animation(wf::geometry_t viewport, double progress,
        const std::map<wayfire_toplevel_view, spread_t>& targets)
    {
        vp_from = state.viewport;
        vp_to   = viewport;
        p_from  = state.progress;
        p_to    = progress;

        spread_anim.clear();
        // views already spread go to their new target (or back to normal)
        for (auto& v : output->wset()->get_views(wf::WSET_MAPPED_ONLY))
        {
            auto from = current_spread(v);
            auto it   = targets.find(v);
            spread_t to = (it != targets.end()) ? it->second : spread_t{};
            if ((it != targets.end()) || (from.scale != 1) || (from.tx != 0) || (from.ty != 0))
            {
                spread_anim[v] = {from, to};
            }
        }

        anim_start = std::chrono::steady_clock::now();
        animating  = true;
        output->render->schedule_redraw();
    }

    void apply_frame(double t)
    {
        state.viewport = lerp_geometry(vp_from, vp_to, t);
        state.progress = lerp(p_from, p_to, t);
        state.current  = current_ws();
        for (auto& [view, ft] : spread_anim)
        {
            set_spread(view, lerp_spread(ft.first, ft.second, t));
        }

        // Only the composition changes per frame. Windows being spread
        // damage their own workspace buffer through the stream. (Damaging
        // every buffer here re-rendered all workspaces at full resolution
        // on every frame - the overview lag on software rendering.)
        if (wall_node)
        {
            wall_node->damage_screen();
        }
    }

    wf::effect_hook_t pre_frame = [=] ()
    {
        if (!animating)
        {
            return;
        }

        double ms = std::chrono::duration<double, std::milli>(
            std::chrono::steady_clock::now() - anim_start).count();
        double t = ms / std::max(1, (int)duration_ms);
        apply_frame(ease_out_cubic(t));
        if (t >= 1.0)
        {
            animating = false;
            if (closing)
            {
                finalize();
                return;
            }
        }

        output->render->schedule_redraw();
    };

    void finalize()
    {
        if (!active)
        {
            return;
        }

        if (drag_helper->view)
        {
            drag_helper->handle_input_released();
        }

        for (auto& v : output->wset()->get_views())
        {
            clear_spread(v);
        }

        active    = false;
        closing   = false;
        animating = false;
        button_pressed = false;
        input_grab->ungrab_input();
        output->deactivate_plugin(&grab_interface);
        output->render->rem_effect(&pre_frame);
        if (wall_node)
        {
            wf::scene::remove_child(wall_node);
            wall_node = nullptr;
        }

        if (focus_on_close && focus_on_close->is_mapped())
        {
            wf::get_core().default_wm->focus_raise_view(focus_on_close);
        }

        focus_on_close = nullptr;
        output->render->schedule_redraw();
        schedule_normalize();
    }

    /* The card wall lives at the front of the WORKSPACE layer: above the
     * windows and the wallpaper, below the shell's panels and overview. */
    void rebuild_wall()
    {
        if (wall_node)
        {
            wf::scene::remove_child(wall_node);
        }

        state.gap_wall   = gap_wall();
        state.radius     = shared_layout().radius;
        state.background = background;
        state.neighbour_dim = neighbour_dim;
        state.buffer_scale  = std::clamp(card_scale(), 0.5, 1.0);
        wall_node = std::make_shared<card_wall_node_t>(output, &state);
        wf::scene::add_front(wf::get_core().scene()->layers[(int)wf::scene::layer::WORKSPACE], wall_node);
    }

    void switch_to(int ws)
    {
        if ((ws == current_ws()) || (ws < 0) || (ws >= ws_count()))
        {
            return;
        }

        // the windows of the old workspace go back to normal while the
        // viewport slides; the new workspace's windows spread out
        for (auto& v : views_on(current_ws()))
        {
            clear_spread(v);
        }

        // wall coordinates do not depend on the current workspace: the
        // viewport simply slides from the old card to the new one
        output->wset()->set_workspace({ws, 0});
        start_animation(card_viewport(ws), 1.0, spread_targets());
    }

    /* ---- input -------------------------------------------------------------- */

    wf::pointf_t local_cursor()
    {
        auto c  = wf::get_core().get_cursor_position();
        auto og = output->get_layout_geometry();
        return {c.x - og.x, c.y - og.y};
    }

    void handle_pointer_button(const wlr_pointer_button_event& ev) override
    {
        if ((ev.button != BTN_LEFT) || !is_active())
        {
            return;
        }

        handle_press(local_cursor(), ev.state == WL_POINTER_BUTTON_STATE_PRESSED);
    }

    void handle_pointer_motion(wf::pointf_t position, uint32_t) override
    {
        handle_motion(position);
    }

    void handle_touch_down(uint32_t, int finger, wf::pointf_t position) override
    {
        if (finger == 0)
        {
            auto og = output->get_layout_geometry();
            handle_press({position.x - og.x, position.y - og.y}, true);
        }
    }

    void handle_touch_up(uint32_t, int finger, wf::pointf_t) override
    {
        if (finger == 0)
        {
            handle_press(press_position, false);
        }
    }

    void handle_touch_motion(uint32_t, int finger, wf::pointf_t position) override
    {
        if (finger == 0)
        {
            handle_motion(position);
        }
    }

    void handle_press(wf::pointf_t local, bool pressed)
    {
        if (pressed)
        {
            button_pressed = true;
            press_position = local;
            drag_helper->set_pending_drag(wf::get_core().get_cursor_position());
            return;
        }

        if (!button_pressed)
        {
            return;
        }

        button_pressed = false;
        if (drag_helper->view)
        {
            drag_helper->handle_input_released();
            return;
        }

        click(press_position);
    }

    void click(wf::pointf_t local)
    {
        auto ws = workspace_at(local);
        if (!ws.has_value())
        {
            close();
        } else if (*ws != current_ws())
        {
            switch_to(*ws);
        } else
        {
            close(wf::find_output_view_at(output, to_current_ws(local)));
        }
    }

    void handle_motion(wf::pointf_t global)
    {
        if (!button_pressed || animating)
        {
            return;
        }

        wf::point_t to = {(int)global.x, (int)global.y};
        if (drag_helper->view)
        {
            drag_helper->handle_motion(to);
            return;
        }

        if (!drag_helper->should_start_pending_drag(to))
        {
            return;
        }

        auto ws = workspace_at(press_position);
        if (!ws.has_value() || (*ws != current_ws()))
        {
            return;
        }

        auto local = to_current_ws(press_position);
        auto view  = wf::find_output_view_at(output, local);
        if (!view || !(view->get_allowed_actions() & (wf::VIEW_ALLOW_WS_CHANGE | wf::VIEW_ALLOW_MOVE)))
        {
            return;
        }

        // the drag shows the window itself, unspread, under the pointer
        clear_spread(view);
        auto bbox = wf::view_bounding_box_up_to(view, TRANSFORMER_NAME);
        wf::move_drag::drag_options_t opts;
        opts.initial_scale   = 1.0 / std::max(0.05, card_scale());
        opts.enable_snap_off = false;
        drag_helper->start_drag(view, wf::move_drag::find_relative_grab(bbox,
            {(int)local.x, (int)local.y}), opts);
        input_grab->set_wants_raw_input(true);
        drag_helper->handle_motion(to);
    }

    wf::signal::connection_t<wf::move_drag::drag_focus_output_signal> on_drag_output_focus =
        [=] (wf::move_drag::drag_focus_output_signal *ev)
    {
        if ((ev->focus_output == output) && is_active())
        {
            drag_helper->set_scale(1.0 / std::max(0.05, card_scale()));
            input_grab->set_wants_raw_input(true);
        }
    };

    /* Dropped: put the window where it was dropped, on whichever workspace
     * card that is (coordinates relative to the current workspace). */
    wf::signal::connection_t<wf::move_drag::drag_done_signal> on_drag_done =
        [=] (wf::move_drag::drag_done_signal *ev)
    {
        if ((ev->focused_output == output) && is_active() && !drag_helper->is_view_held_in_place())
        {
            auto og    = wf::origin(output->get_layout_geometry());
            auto local = to_current_ws({1.0 * ev->grab_position.x - og.x, 1.0 * ev->grab_position.y - og.y});
            ev->grab_position = wf::point_t{(int)local.x, (int)local.y} + og;
            wf::move_drag::adjust_view_on_output(ev);
        }

        input_grab->set_wants_raw_input(false);
        button_pressed = false;
        if (is_active())
        {
            // re-spread the current workspace and let the grid follow
            schedule_normalize();
            std::map<wayfire_toplevel_view, spread_t> targets = spread_targets();
            start_animation(card_viewport(current_ws()), 1.0, targets);
        }
    };

    /* ---- dynamic workspaces ------------------------------------------------- */

    void schedule_normalize()
    {
        idle_normalize.run_once([=] () { normalize_workspaces(); });
    }

    void normalize_workspaces()
    {
        // never while something animates the workspaces
        if (animating || drag_helper->view || output->is_plugin_active("vswitch"))
        {
            return;
        }

        auto wset = output->wset();
        int count = ws_count();
        int cur   = current_ws();

        auto used = [&] ()
        {
            std::vector<bool> u(count, false);
            for (auto& v : wset->get_views(wf::WSET_MAPPED_ONLY))
            {
                if ((v->role == wf::VIEW_ROLE_TOPLEVEL) && !v->sticky)
                {
                    int x = wset->get_view_main_workspace(v).x;
                    if ((x >= 0) && (x < count))
                    {
                        u[x] = true;
                    }
                }
            }

            return u;
        };

        // remove empty workspaces in the middle (not the one we are on)
        auto u = used();
        for (int i = count - 2; i >= 0; i--)
        {
            bool later_used = false;
            for (int j = i + 1; j < count; j++)
            {
                later_used |= u[j];
            }

            if (u[i] || (i == cur) || !later_used)
            {
                continue;
            }

            for (auto& v : wset->get_views(wf::WSET_MAPPED_ONLY))
            {
                auto ws = wset->get_view_main_workspace(v);
                if (ws.x > i)
                {
                    wset->move_to_workspace(v, {ws.x - 1, ws.y});
                }
            }

            if (cur > i)
            {
                cur--;
                wset->set_workspace({cur, 0}, {});
            }

            u = used();
        }

        int last = -1;
        for (int i = 0; i < count; i++)
        {
            if (u[i])
            {
                last = i;
            }
        }

        int wanted = std::clamp(std::max(last + 2, cur + 1), 1, MAX_WORKSPACES);
        if (wanted != count)
        {
            wset->set_workspace_grid_size({wanted, 1});
        }
    }

    wf::signal::connection_t<wf::view_mapped_signal> on_view_mapped = [=] (auto)
    {
        schedule_normalize();
        if (is_active() && !animating)
        {
            start_animation(card_viewport(current_ws()), 1.0, spread_targets());
        }
    };

    wf::signal::connection_t<wf::view_unmapped_signal> on_view_unmapped = [=] (auto)
    {
        schedule_normalize();
    };

    wf::signal::connection_t<wf::view_change_workspace_signal> on_view_change_workspace = [=] (auto)
    {
        schedule_normalize();
    };

    wf::signal::connection_t<wf::workspace_changed_signal> on_workspace_changed = [=] (auto)
    {
        schedule_normalize();
    };

    wf::signal::connection_t<wf::workspace_grid_changed_signal> on_grid_changed = [=] (auto)
    {
        if (active)
        {
            rebuild_wall();
            state.viewport = closing ? ws_rect(current_ws()) : card_viewport(current_ws());
            vp_to = state.viewport;
            wall_node->damage_all();
        }
    };
};

/* ---- global part: IPC ------------------------------------------------------- */

class splash_overview_global_t : public wf::plugin_interface_t,
    public wf::per_output_tracker_mixin_t<splash_overview_t>
{
    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;

    splash_overview_t *instance_for(const wf::json_t& data)
    {
        wf::output_t *output = nullptr;
        if (data.has_member("output-id") && data["output-id"].is_int())
        {
            output = wf::ipc::find_output_by_id((int)data["output-id"]);
        }

        if (!output)
        {
            output = wf::get_core().seat->get_active_output();
        }

        if (!output || !output_instance.count(output))
        {
            return nullptr;
        }

        return output_instance[output].get();
    }

    wf::ipc::method_callback ipc_open = [=] (wf::json_t data)
    {
        if (auto inst = instance_for(data))
        {
            return inst->open() ? wf::ipc::json_ok() : wf::ipc::json_error("cannot activate");
        }

        return wf::ipc::json_error("no output");
    };

    wf::ipc::method_callback ipc_close = [=] (wf::json_t data)
    {
        if (auto inst = instance_for(data))
        {
            inst->close();
        }

        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback ipc_toggle = [=] (wf::json_t data)
    {
        if (auto inst = instance_for(data))
        {
            inst->toggle();
        }

        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback ipc_info = [=] (wf::json_t data)
    {
        auto response = wf::ipc::json_ok();
        if (auto inst = instance_for(data))
        {
            response["active"]  = inst->is_active();
            response["current"] = inst->current_ws();
            response["count"]   = inst->ws_count();
        }

        return response;
    };

    wf::ipc::method_callback ipc_set_layout = [=] (wf::json_t data)
    {
        auto& l = shared_layout();
        l.card = {
            (int)wf::ipc::json_get_int64(data, "x"),
            (int)wf::ipc::json_get_int64(data, "y"),
            (int)wf::ipc::json_get_int64(data, "width"),
            (int)wf::ipc::json_get_int64(data, "height"),
        };
        if (data.has_member("gap") && data["gap"].is_int())
        {
            l.gap = (int)data["gap"];
        }

        if (data.has_member("radius") && data["radius"].is_int())
        {
            l.radius = (int)data["radius"];
        }

        l.from_shell = true;
        return wf::ipc::json_ok();
    };

  public:
    void init() override
    {
        init_output_tracking();
        ipc_repo->register_method("splash-overview/open", ipc_open);
        ipc_repo->register_method("splash-overview/close", ipc_close);
        ipc_repo->register_method("splash-overview/toggle", ipc_toggle);
        ipc_repo->register_method("splash-overview/info", ipc_info);
        ipc_repo->register_method("splash-overview/set-layout", ipc_set_layout);
    }

    void fini() override
    {
        ipc_repo->unregister_method("splash-overview/open");
        ipc_repo->unregister_method("splash-overview/close");
        ipc_repo->unregister_method("splash-overview/toggle");
        ipc_repo->unregister_method("splash-overview/info");
        ipc_repo->unregister_method("splash-overview/set-layout");
        fini_output_tracking();
    }
};
} // namespace splash

DECLARE_WAYFIRE_PLUGIN(splash::splash_overview_global_t);
