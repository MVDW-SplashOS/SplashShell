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
 * The backdrop is the blurred wallpaper splash-shell renders (GNOME with
 * "Blur my Shell"): a PNG it hands over with set-backdrop, cover-scaled
 * over each output and tinted. The cards are drawn with a rounded-corner
 * shader (GLES); without GLES the corners are masked in the backdrop colour.
 *
 * Scrolling switches workspaces like GNOME: anywhere in the overview, and
 * with the scroll_modifier (Super) held on the desktop. The window under the
 * pointer has GNOME's close button on its corner; middle-clicking a window
 * closes it too.
 *
 * IPC (for splash-shell):
 *   splash-overview/open, /close, /toggle   ({} or {"output-id": N})
 *   splash-overview/info                    -> {active, current, count}
 *   splash-overview/set-layout              {x, y, width, height, gap, radius,
 *                                            thumbnails: {x, y, width, height,
 *                                                         gap, radius, top, size}}
 *       the current card in output-local coordinates (the shell positions
 *       its search field and dash around it); `thumbnails`: the card and
 *       the strip of workspace thumbnails above it, used with more than two
 *       workspaces (GNOME)
 *   splash-overview/set-backdrop            {path, tint: [r, g, b, a]}
 *       the blurred wallpaper (PNG), "" for the plain background colour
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
#include <wayfire/opengl.hpp>
#include <wayfire/bindings-repository.hpp>
#include <wayfire/output-layout.hpp>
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
#include <utility>

namespace splash
{
static const std::string TRANSFORMER_NAME = "splash-overview";
static constexpr int MAX_WORKSPACES = 16;

/* ---- shared layout (set by the shell over IPC) ------------------------ */

/* where the current workspace's card goes, its gap to the neighbours and
 * its corner radius - once without, once with the thumbnails strip */
struct card_mode_t
{
    wf::geometry_t card = {0, 0, 0, 0}; // output-local
    int gap    = 24;
    int radius = 22;
};

struct layout_t
{
    bool from_shell = false;
    card_mode_t plain, thumbs;
    int thumbs_top    = 0; // the thumbnails strip (with its padding)
    int thumbs_height = 0;
};

/* GNOME: thumbnails show with more than this many workspaces */
static constexpr int THUMBNAILS_THRESHOLD = 2;
/* GNOME's .workspace-thumbnails padding/spacing, thumbnail and indicator */
static constexpr int THUMB_PADDING = 6;
static constexpr int THUMB_RADIUS  = 4;
static constexpr int THUMB_INDICATOR = 3;
static constexpr int THUMB_INDICATOR_RADIUS = 8;
static const wf::color_t THUMB_ACCENT = {0.208, 0.518, 0.894, 1.0}; // #3584e4

static layout_t& shared_layout()
{
    static layout_t layout;
    return layout;
}

/* ---- the backdrop: splash-shell's blurred wallpaper ------------------------ */

struct backdrop_t
{
    std::unique_ptr<wf::owned_texture_t> texture;
    wf::color_t tint = {0, 0, 0, 0};
};

static backdrop_t& shared_backdrop()
{
    static backdrop_t backdrop;
    return backdrop;
}

/* The wall's (output-local) box covered by the backdrop texture: crop the
 * image to the output's aspect, centered. */
static wlr_fbox backdrop_source(wf::dimensions_t tex, wf::dimensions_t out)
{
    double s  = std::max(1.0 * out.width / std::max(1, tex.width), 1.0 * out.height / std::max(1, tex.height));
    double sw = out.width / s, sh = out.height / s;
    return {(tex.width - sw) / 2.0, (tex.height - sh) / 2.0, sw, sh};
}

/* ---- rounded cards (GLES) -------------------------------------------------- */

static const char *card_vertex_shader = R"(
#version 100
attribute highp vec2 position;
attribute highp vec2 uv_in;
varying highp vec2 uvpos;
uniform mat4 mvp;

void main()
{
    gl_Position = mvp * vec4(position, 0.0, 1.0);
    uvpos = uv_in;
})";

/* The texture (or the premultiplied `solid` colour) inside a rounded
 * rectangle of `size` (framebuffer pixels) with corner `radius`,
 * antialiased; rgb scaled by `dim`, everything by `alpha`. */
static const char *card_fragment_shader = R"(
#version 100
@builtin_ext@
precision highp float;

@builtin@
varying highp vec2 uvpos;
uniform vec2 size;
uniform float radius;
uniform float dim;
uniform float alpha;
uniform vec4 solid;
uniform float use_solid;

void main()
{
    vec2 p = uvpos * size;
    vec2 q = abs(p - size * 0.5) - (size * 0.5 - vec2(radius));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float coverage = clamp(0.5 - d, 0.0, 1.0);
    vec4 c = use_solid > 0.5 ? solid : get_pixel(uvpos);
    gl_FragColor = vec4(c.rgb * dim, c.a) * coverage * alpha;
})";

struct card_program_t
{
    OpenGL::program_t program;
    bool compiled = false;
    bool failed   = false;
};

static card_program_t& card_program()
{
    static card_program_t p;
    return p;
}

/* GNOME 47's overview layout when the shell has not sent its own (the
 * same numbers as splash-shell's src/layout.rs): below the 32px panel,
 * spacing 2% of the height, the 54px search block, the dash (64px icons
 * + 48px) at the bottom, the card in between at the screen's aspect. */
static layout_t default_layout(wf::dimensions_t screen)
{
    layout_t l;
    int below   = std::max(0, screen.height - 32);
    int spacing = (int)std::round(below * 0.02);
    int dash    = 64 + 48;
    l.thumbs_top    = 32 + 54 + (int)std::round(spacing * 0.6);
    l.thumbs_height = (int)std::round(below * 0.05);
    for (bool thumbs : {false, true})
    {
        auto& m = thumbs ? l.thumbs : l.plain;
        int top = l.thumbs_top + (thumbs ? l.thumbs_height + (int)std::round(spacing * 0.4) : 0);
        int h   = std::max(100, screen.height - dash - spacing - top);
        int w   = (int)std::round(1.0 * h * screen.width / std::max(1, screen.height));
        m.card   = {double((screen.width - w) / 2), double(top), double(w), double(h)};
        m.gap    = (int)std::clamp((screen.width - w) / 2.0 - w * 0.4, 24.0, 80.0);
        m.radius = (int)std::round(30.0 * w / std::max(1, screen.width));
    }

    return l;
}

/* A critically damped spring: starts gently, settles softly, never
 * overshoots. */
static double ease_spring(double t)
{
    constexpr double k = 7.0;
    auto f = [] (double x) { return 1.0 - (1.0 + k * x) * std::exp(-k * x); };
    return f(std::clamp(t, 0.0, 1.0)) / f(1.0);
}

template<class T>
static T lerp(T a, T b, double t)
{
    return a + (b - a) * t;
}

static wf::geometry_t lerp_geometry(wf::geometry_t a, wf::geometry_t b, double t)
{
    return {
        std::round(lerp<double>(a.x, b.x, t)),
        std::round(lerp<double>(a.y, b.y, t)),
        std::round(lerp<double>(a.width, b.width, t)),
        std::round(lerp<double>(a.height, b.height, t)),
    };
}

/* ---- a workspace stream without the shell's panels -------------------- */

/* Renders one workspace like wf::workspace_stream_node_t, but only the
 * WORKSPACE, BOTTOM and BACKGROUND layers. */
class card_stream_node_t : public wf::scene::node_t
{
    class instance_t : public wf::scene::render_instance_t
    {
        card_stream_node_t *self;
        std::vector<wf::scene::render_instance_uptr> instances;
        std::vector<bool> is_desktop_environment;

        wf::pointf_t get_offset()
        {
            auto g   = self->output->get_relative_geometry();
            auto cws = self->output->wset()->get_current_workspace();
            return {(self->ws.x - cws.x) * g.width, (self->ws.y - cws.y) * g.height};
        }

        /* What is in `layer` on this output, front to back. Windows that are
         * always on top have a node of their own beside the output's
         * (wm-actions): without it they were missing from the cards. */
        static std::vector<wf::scene::node_ptr> children_on(wf::output_t *output, wf::scene::layer layer)
        {
            std::vector<wf::scene::node_ptr> result;
            for (auto& node : wf::get_core().scene()->layers[(int)layer]->get_children())
            {
                auto part = std::dynamic_pointer_cast<wf::scene::output_node_t>(node);
                if (part && (part->get_output() == output) && part->is_enabled())
                {
                    auto children = part->get_children();
                    result.insert(result.end(), children.begin(), children.end());
                }
            }

            return result;
        }

      public:
        instance_t(card_stream_node_t *self, wf::scene::damage_callback push_damage)
        {
            this->self = self;
            auto translated = [this, push_damage] (wf::regionf_t damage)
            {
                damage += -get_offset();
                push_damage(damage);
            };

            // front to back, like the scenegraph: instructions are
            // scheduled top first, and an opaque wallpaper scheduled before
            // the windows would take all the damage (no windows in the card)
            for (auto layer : {wf::scene::layer::WORKSPACE, wf::scene::layer::BOTTOM,
                wf::scene::layer::BACKGROUND})
            {
                for (auto& ch : children_on(self->output, layer))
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
            const wf::render_target_t& target, wf::regionf_t& damage) override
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

        void compute_visibility(wf::output_t *output, wf::regionf_t& visible) override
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

/* ---- the close button on a window ----------------------------------------- */

/* GNOME's .window-close: a 30px circle, its middle on the window's top right
 * corner; around it room for the shadow */
static constexpr int CLOSE_SIZE   = 30;
static constexpr int CLOSE_SHADOW = 5;
static constexpr double CLOSE_FADE_MS = 150;

struct close_button_t
{
    wf::pointf_t center = {0, 0}; // output-local
    double alpha = 0;
    bool hovered = false;

    wf::geometry_t box() const
    {
        double r = CLOSE_SIZE / 2.0 + CLOSE_SHADOW;
        return {center.x - r, center.y - r, 2 * r, 2 * r};
    }

    bool contains(wf::pointf_t p) const
    {
        return std::hypot(p.x - center.x, p.y - center.y) <= CLOSE_SIZE / 2.0;
    }

    bool operator ==(const close_button_t& o) const
    {
        return (center.x == o.center.x) && (center.y == o.center.y) && (alpha == o.alpha) &&
               (hovered == o.hovered);
    }
};

static std::unique_ptr<wf::owned_texture_t> draw_close_button(double scale, bool hovered)
{
    const double size = CLOSE_SIZE + 2 * CLOSE_SHADOW, c = size / 2, r = CLOSE_SIZE / 2.0;
    int pixels   = std::max(1, (int)std::ceil(size * scale));
    auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pixels, pixels);
    auto cr = cairo_create(surface);
    cairo_scale(cr, pixels / size, pixels / size);
    for (int i = CLOSE_SHADOW - 1; i > 0; i--)
    {
        cairo_arc(cr, c, c + 1, r + i - 1, 0, 2 * M_PI);
        cairo_set_source_rgba(cr, 0, 0, 0, 0.09);
        cairo_fill(cr);
    }

    double grey = hovered ? 0.36 : 0.25;
    cairo_arc(cr, c, c, r, 0, 2 * M_PI);
    cairo_set_source_rgb(cr, grey, grey, grey + 0.01);
    cairo_fill(cr);

    // the cross of window-close-symbolic
    const double x = 4.5;
    cairo_set_source_rgb(cr, 1, 1, 1);
    cairo_set_line_width(cr, 2);
    cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
    cairo_move_to(cr, c - x, c - x);
    cairo_line_to(cr, c + x, c + x);
    cairo_move_to(cr, c + x, c - x);
    cairo_line_to(cr, c - x, c + x);
    cairo_stroke(cr);
    cairo_destroy(cr);
    cairo_surface_flush(surface);
    auto texture = std::make_unique<wf::owned_texture_t>(surface);
    cairo_surface_destroy(surface);
    return texture;
}

/* ---- the strip of workspace cards ---------------------------------------- */

struct wall_state_t
{
    close_button_t close_button;

    wf::geometry_t viewport; // wall coordinates shown on the output
    int gap_wall = 0;        // gap between workspaces, wall coordinates
    double progress = 0;     // 0 = desktop, 1 = overview (radius, dimming)
    double radius   = 20;    // card corner radius at progress 1 (output px)
    int current     = 0;
    wf::color_t background = {0.078, 0.078, 0.086, 1.0}; // #141416
    double neighbour_dim   = 0.80;
    std::vector<wf::geometry_t> thumbs; // workspace thumbnails, output-local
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
                auto push_child = [=] (const wf::regionf_t& damage)
                {
                    self->buffer_damage[i] |= damage;
                    // the screen area of this card
                    wf::regionf_t screen;
                    for (auto& rect : damage)
                    {
                        auto box = geometry_from_pixman_box(rect) + wf::origin(self->ws_rect(i));
                        screen |= wf::scale_box(self->state->viewport, self->get_bounding_box(), box);
                    }

                    // the workspace's thumbnail shows the same buffer
                    auto origin = wf::origin(self->get_bounding_box());
                    for (auto& t : self->state->thumbs)
                    {
                        screen |= t + origin;
                    }

                    push_damage(screen);
                };
                self->streams[i]->gen_render_instances(instances[i], push_child, self->output);
            }
        }

        void schedule_instructions(std::vector<wf::scene::render_instruction_t>& instructions,
            const wf::render_target_t& target, wf::regionf_t& damage) override
        {
            // refresh the card buffers that are visible and damaged
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                auto r = self->ws_rect(i);
                // one that is only visible as a thumbnail waits until the
                // overview is open
                if (!(self->state->viewport & r) &&
                    (self->state->thumbs.empty() || (self->state->progress < 1)))
                {
                    continue;
                }

                wf::regionf_t visible_damage = self->buffer_damage[i];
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

            auto out = self->get_bounding_box();

            auto& backdrop = shared_backdrop();
            if (auto tex = backdrop.texture ? backdrop.texture->get_texture() : nullptr)
            {
                tex->set_source_box(backdrop_source(backdrop.texture->get_size(), wf::dimensions(out)));
                tex->set_filter_mode(WLR_SCALE_FILTER_BILINEAR);
                data.pass->add_texture(tex, data.target, out, data.damage);
                if (backdrop.tint.a > 0)
                {
                    data.pass->add_rect(backdrop.tint, data.target, out, data.damage);
                }
            }

            for (size_t i = 0; i < self->streams.size(); i++)
            {
                auto geometry = wf::scale_box(st.viewport, out, self->ws_rect(i));
                if ((geometry.x > out.x + out.width) || (geometry.x + geometry.width < out.x))
                {
                    continue;
                }

                double dim = ((int)i != st.current) ? lerp(1.0, st.neighbour_dim, st.progress) : 1.0;
                double radius = st.radius * st.progress;
                if (self->render_rounded(data, self->buffers[i].get_texture(), geometry, radius, dim))
                {
                    continue;
                }

                // whole pixels: the corner masks have to end where the card does
                geometry = wf::from_integer_box(wf::to_integer_box(geometry));
                auto tex = wf::texture_t::from_aux(self->buffers[i]);
                tex->set_filter_mode(WLR_SCALE_FILTER_BILINEAR);
                data.pass->add_texture(tex, data.target, geometry, data.damage);

                if (dim < 1.0)
                {
                    data.pass->add_rect({0, 0, 0, 1.0 - dim}, data.target, geometry, data.damage);
                }

                self->add_corners(data, geometry, radius);
            }

            // GNOME's workspace thumbnails above the card, the current one
            // framed in the accent colour; they fade with the overview
            for (size_t i = 0; i < st.thumbs.size() && i < self->streams.size(); i++)
            {
                auto t = st.thumbs[i] + wf::origin(out);
                if ((int)i == st.current)
                {
                    double b = THUMB_INDICATOR;
                    wf::geometry_t frame = {t.x - b, t.y - b, t.width + 2 * b, t.height + 2 * b};
                    self->render_rounded(data, self->buffers[i].get_texture(), frame,
                        THUMB_INDICATOR_RADIUS, 1.0, st.progress, THUMB_ACCENT);
                }

                self->render_rounded(data, self->buffers[i].get_texture(), t, THUMB_RADIUS, 1.0, st.progress);
            }

            if (st.close_button.alpha > 0)
            {
                data.pass->add_texture(self->close_texture(data.target.scale, st.close_button.hovered),
                    data.target, st.close_button.box() + wf::origin(out), data.damage, st.close_button.alpha);
            }
        }

        void compute_visibility(wf::output_t *output, wf::regionf_t&) override
        {
            for (size_t i = 0; i < self->streams.size(); i++)
            {
                wf::regionf_t ws_region = self->streams[i]->get_bounding_box();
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
    std::vector<wf::regionf_t> buffer_damage;

    /* corner mask: the backdrop colour with a transparent disc, 2r x 2r */
    std::unique_ptr<wf::owned_texture_t> corner_tex;
    int corner_tex_radius = 0;

    /* the close button, without and with the pointer on it */
    std::unique_ptr<wf::owned_texture_t> close_tex[2];
    double close_tex_scale = 0;

    std::shared_ptr<wf::texture_t> close_texture(double scale, bool hovered)
    {
        if (close_tex_scale != scale)
        {
            close_tex[0]    = draw_close_button(scale, false);
            close_tex[1]    = draw_close_button(scale, true);
            close_tex_scale = scale;
        }

        auto tex = close_tex[hovered]->get_texture();
        tex->set_filter_mode(WLR_SCALE_FILTER_BILINEAR);
        return tex;
    }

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

    /* Draw a card through the rounded-corner shader. False without GLES
     * (or when the shader failed): the caller falls back to corner masks. */
    bool render_rounded(const wf::scene::render_instruction_t& data, wlr_texture *texture,
        wf::geometry_t card, double radius, double dim, double alpha = 1.0,
        std::optional<wf::color_t> solid = {})
    {
        auto& cp = card_program();
        if (cp.failed || !texture)
        {
            return false;
        }

        return data.pass->custom_gles_subpass([&]
        {
            if (!cp.compiled)
            {
                cp.program.compile(card_vertex_shader, card_fragment_shader);
                cp.compiled = true;
            }

            auto tex = wf::gles_texture_t{texture};
            cp.program.use(tex.type);
            cp.program.set_active_texture(tex);

            const float x1 = card.x, y1 = card.y, x2 = card.x + card.width, y2 = card.y + card.height;
            const float pos[] = {x1, y2, x2, y2, x2, y1, x1, y1};
            const float uv[]  = {0, 0, 1, 0, 1, 1, 0, 1};
            cp.program.attrib_pointer("position", 2, 0, pos);
            cp.program.attrib_pointer("uv_in", 2, 0, uv);
            cp.program.uniformMatrix4f("mvp", wf::gles::render_target_orthographic_projection(data.target));
            float scale = data.target.scale;
            cp.program.uniform2f("size", card.width * scale, card.height * scale);
            cp.program.uniform1f("radius", std::min<double>(radius, std::min(card.width, card.height) / 2) * scale);
            cp.program.uniform1f("dim", dim);
            cp.program.uniform1f("alpha", alpha);
            auto c = solid.value_or(wf::color_t{0, 0, 0, 0});
            cp.program.uniform4f("solid", glm::vec4(c.r * c.a, c.g * c.a, c.b * c.a, c.a));
            cp.program.uniform1f("use_solid", solid ? 1.0 : 0.0);

            GL_CALL(glEnable(GL_BLEND));
            GL_CALL(glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA));
            wf::gles::for_each_scissor_rect(data.target, data.damage, []
            {
                GL_CALL(glDrawArrays(GL_TRIANGLE_FAN, 0, 4));
            });

            GL_CALL(glDisable(GL_SCISSOR_TEST));
            cp.program.deactivate();
        });
    }

    /* Cover the card's four corners with quarter masks of radius r. */
    void add_corners(const wf::scene::render_instruction_t& data, wf::geometry_t card, double r)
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
            tex->set_source_box(wlr_fbox{c.sx, c.sy, q, q});
            tex->set_filter_mode(WLR_SCALE_FILTER_BILINEAR);
            data.pass->add_texture(tex, data.target, wf::geometry_t{c.x, c.y, r, r}, data.damage);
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

    /* One place on the output (output-local) looks different. */
    void damage_box(wf::geometry_t box)
    {
        wf::scene::damage_node(shared_from_this(), box + wf::origin(get_bounding_box()));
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
    double alpha = 1;

    bool operator ==(const spread_t& o) const
    {
        return (std::abs(scale - o.scale) < 1e-4) && (std::abs(tx - o.tx) < 0.01) &&
               (std::abs(ty - o.ty) < 0.01) && (std::abs(alpha - o.alpha) < 1e-3);
    }
};

static spread_t lerp_spread(spread_t a, spread_t b, double t)
{
    return {lerp(a.scale, b.scale, t), lerp(a.tx, b.tx, t), lerp(a.ty, b.ty, t), lerp(a.alpha, b.alpha, t)};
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
            double s = std::min({1.0, (cw - pad) / std::max(1.0, b.width),
                (ch - pad) / std::max(1.0, b.height)});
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
        double s = std::min({1.0, (cw - pad) / std::max(1.0, b.width),
            (ch - pad) / std::max(1.0, b.height)});
        result[views[i]] = {s, cx - (b.x + b.width / 2.0), cy - (b.y + b.height / 2.0)};
    }

    return result;
}

/* A dragged window, as in GNOME Shell: at most this long on its longest side
 * and see-through, so that the workspaces below it stay visible. */
static constexpr double DRAG_SIZE  = 256;
static constexpr double DRAG_ALPHA = 100.0 / 255;

/* What a drag looked like when it was let go (the drag may end on another
 * output than it began): from there the window glides to its place. */
struct dropped_t
{
    wf::geometry_t box{0, 0, 0, 0}; // output-layout coordinates
    double alpha   = 1;
    bool cancelled = false; // the overview closes: back to where it was
};

static dropped_t& shared_drop()
{
    static dropped_t drop;
    return drop;
}

/* ---- the per-output plugin --------------------------------------------------- */

class splash_overview_t : public wf::per_output_plugin_instance_t,
    public wf::pointer_interaction_t, public wf::touch_interaction_t
{
    wf::option_wrapper_t<int> duration_ms{"splash-overview/duration"};
    wf::option_wrapper_t<wf::color_t> background{"splash-overview/background"};
    wf::option_wrapper_t<double> neighbour_dim{"splash-overview/neighbour_dim"};
    wf::option_wrapper_t<wf::keybinding_t> scroll_modifier{"splash-overview/scroll_modifier"};
    wf::option_wrapper_t<wf::activatorbinding_t> workspace_left{"splash-overview/workspace_left"};
    wf::option_wrapper_t<wf::activatorbinding_t> workspace_right{"splash-overview/workspace_right"};

    /* scrolling: one workspace per wheel notch / per stretch of touchpad
     * scrolling, then a pause so one flick does not race through them */
    double scroll_acc = 0;
    std::chrono::steady_clock::time_point last_scroll_switch;

    wf::shared_data::ref_ptr_t<wf::move_drag::core_drag_t> drag_helper;
    std::unique_ptr<wf::input_grab_t> input_grab;
    std::shared_ptr<card_wall_node_t> wall_node;
    wall_state_t state;

    bool active  = false;
    bool closing = false;

    /* an open that came while another plugin held the output (vswitch
     * sliding to a workspace, a window being moved): retried until it lets
     * go, as GNOME never drops a Super press */
    wf::wl_timer<true> pending_open;
    std::chrono::steady_clock::time_point pending_since;
    static constexpr int PENDING_OPEN_MS = 1500;
    bool button_pressed = false;
    wf::pointf_t press_position;
    wayfire_toplevel_view focus_on_close = nullptr;
    bool own_switch   = false; // we change the workspace ourselves
    double drag_start = 1;     // the dragged window's scale when it was grabbed

    // animation: viewport, progress and window spread go from *_from to *_to
    static constexpr double MAX_FRAME_MS = 34.0;
    double anim_ms = 0; // how far the animation is
    std::chrono::steady_clock::time_point anim_last; // its previous frame
    bool animating = false;
    wf::geometry_t vp_from, vp_to;
    double p_from = 0, p_to = 0;
    std::map<wayfire_toplevel_view, std::pair<spread_t, spread_t>> spread_anim;

    wf::wl_idle_call idle_normalize;
    wf::wl_idle_call idle_respread;

    /* the close button: on the window the pointer is on */
    bool pointer_inside = false; // not on the shell's search field, dash, ...
    wayfire_toplevel_view close_view  = nullptr;
    wayfire_toplevel_view close_asked = nullptr; // closed here: its question is shown
    bool close_pressed = false;
    std::chrono::steady_clock::time_point close_last; // the fade's previous frame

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
        wf::get_core().bindings->add_axis(scroll_modifier, &on_modifier_scroll);
        output->add_activator(workspace_left, &on_workspace_left);
        output->add_activator(workspace_right, &on_workspace_right);
        schedule_normalize();
    }

    void fini() override
    {
        wf::get_core().bindings->rem_binding(&on_modifier_scroll);
        output->rem_binding(&on_workspace_left);
        output->rem_binding(&on_workspace_right);
        pending_open.disconnect();
        if (active)
        {
            finalize();
        }

        idle_normalize.disconnect();
        idle_respread.disconnect();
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

    layout_t current_layout()
    {
        auto& l = shared_layout();
        if (l.from_shell && (l.plain.card.width > 0))
        {
            return l;
        }

        return default_layout(wf::dimensions(output->get_relative_geometry()));
    }

    bool show_thumbs()
    {
        return ws_count() > THUMBNAILS_THRESHOLD;
    }

    card_mode_t card_mode()
    {
        auto l = current_layout();
        return show_thumbs() ? l.thumbs : l.plain;
    }

    wf::geometry_t card_rect()
    {
        return card_mode().card;
    }

    /* GNOME's workspace thumbnails, output-local: a centered row */
    std::vector<wf::geometry_t> thumbs_rects()
    {
        std::vector<wf::geometry_t> rects;
        if (!show_thumbs())
        {
            return rects;
        }

        auto l    = current_layout();
        auto size = output->get_screen_size();
        int th    = std::max(8, l.thumbs_height - 2 * THUMB_PADDING);
        int tw    = (int)std::round(1.0 * th * size.width / std::max(1.0, size.height));
        int n     = ws_count();
        int total = n * tw + (n - 1) * THUMB_PADDING;
        int x     = (size.width - total) / 2;
        for (int i = 0; i < n; i++)
        {
            rects.push_back({double(x + i * (tw + THUMB_PADDING)), double(l.thumbs_top + THUMB_PADDING),
                double(tw), double(th)});
        }

        return rects;
    }

    double card_scale()
    {
        return 1.0 * card_rect().width / std::max(1.0, output->get_screen_size().width);
    }

    int gap_wall()
    {
        return (int)std::round(card_mode().gap / std::max(0.05, card_scale()));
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
            std::round(r.x - c.x / s),
            std::round(r.y - c.y / s),
            std::round(size.width / s),
            std::round(size.height / s),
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
            // one on all workspaces is always on the current one
            if ((v->role == wf::VIEW_ROLE_TOPLEVEL) &&
                (output->wset()->get_view_main_workspace(v).x == ws))
            {
                result.push_back(v);
            }
        }

        return result;
    }

    /* the windows of every workspace spread out, each on its own card */
    std::map<wayfire_toplevel_view, spread_t> spread_targets()
    {
        auto size = output->get_screen_size();
        std::map<wayfire_toplevel_view, spread_t> result;
        for (int i = 0; i < ws_count(); i++)
        {
            wf::geometry_t area = {
                std::floor(size.width * 0.04) + (i - current_ws()) * size.width, std::floor(size.height * 0.05),
                std::floor(size.width * 0.92), std::floor(size.height * 0.90),
            };
            result.merge(compute_spread(views_on(i), area));
        }

        return result;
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
        tr->alpha = s.alpha;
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

        return {tr->scale_x, tr->translation_x, tr->translation_y, tr->alpha};
    }

    void clear_spread(wayfire_toplevel_view view)
    {
        view->get_transformed_node()->rem_transformer(TRANSFORMER_NAME);
    }

    /* ---- the close button ---------------------------------------------------- */

    /* the window's top right corner (without its shadow), output-local */
    wf::pointf_t corner_of(wayfire_toplevel_view view)
    {
        auto g = view->get_geometry();
        wf::pointf_t corner = {g.x + g.width, g.y};
        if (auto tr = view->get_transformed_node()->get_transformer<wf::scene::view_2d_transformer_t>(
            TRANSFORMER_NAME))
        {
            corner = tr->to_global(corner);
        }

        auto r    = ws_rect(current_ws());
        auto vp   = state.viewport;
        auto size = output->get_screen_size();
        return {(r.x + corner.x - vp.x) * size.width / vp.width,
            (r.y + corner.y - vp.y) * size.height / vp.height};
    }

    bool on_close_button(wf::pointf_t local)
    {
        return close_view && state.close_button.contains(local);
    }

    /* Which window has the button: as in GNOME only once the windows stand
     * still, and none during a drag. */
    void update_hover()
    {
        wayfire_toplevel_view view = nullptr;
        bool on_button = false;
        if (is_active() && !animating && pointer_inside && !drag_helper->view)
        {
            auto local = local_cursor();
            auto ws    = workspace_at(local);
            on_button  = on_close_button(local);
            if (on_button)
            {
                // half of it is beside the window
                view = close_view;
            } else if (ws.has_value() && (*ws == current_ws()))
            {
                view = wf::find_output_view_at(output, to_current_ws(local));
            }

            if (view && (view->role != wf::VIEW_ROLE_TOPLEVEL))
            {
                view = nullptr;
            }
        }

        auto next = state.close_button;
        if (view && (view != close_view))
        {
            next.center = corner_of(view);
            next.alpha  = 0;
            on_button   = next.contains(local_cursor());
        }

        if (view != close_view)
        {
            close_view = view;
            close_last = {};
            output->render->schedule_redraw();
        }

        next.hovered = on_button;
        set_close_button(next);
    }

    void set_close_button(close_button_t next)
    {
        auto old = state.close_button;
        state.close_button = next;
        if (wall_node && !(old == next))
        {
            wall_node->damage_box(old.box());
            wall_node->damage_box(next.box());
        }
    }

    /* the windows start to move: the button is gone at once */
    void drop_close_button()
    {
        close_view    = nullptr;
        close_pressed = false;
        auto next = state.close_button;
        next.alpha   = 0;
        next.hovered = false;
        set_close_button(next);
    }

    /* Every frame: the fade, and the corner of a window that changes its size. */
    void close_button_frame()
    {
        auto next = state.close_button;
        double to = close_view ? 1.0 : 0.0;
        if (close_view)
        {
            next.center = corner_of(close_view);
        }

        if (next.alpha != to)
        {
            auto now    = std::chrono::steady_clock::now();
            double step = (close_last == std::chrono::steady_clock::time_point{}) ? 0.0 :
                std::chrono::duration<double, std::milli>(now - close_last).count() / CLOSE_FADE_MS;
            close_last = now;
            // Reduced Animations: there at once
            step = (duration_ms > 0) ? step : 1.0;
            next.alpha = (to > next.alpha) ? std::min(to, next.alpha + step) : std::max(to, next.alpha - step);
            output->render->schedule_redraw();
        }

        set_close_button(next);
    }

    void close_window(wayfire_toplevel_view view)
    {
        close_asked = view;
        view->close();
    }

    void handle_pointer_enter(wf::pointf_t) override
    {
        pointer_inside = true;
        update_hover();
    }

    void handle_pointer_leave() override
    {
        pointer_inside = false;
        update_hover();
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
                if (pending_open.is_connected())
                {
                    return true;
                }

                /* busy (another plugin's grab): try again for a moment */
                pending_since = std::chrono::steady_clock::now();
                pending_open.set_timeout(30, [=] ()
                {
                    if (output->can_activate_plugin(&grab_interface))
                    {
                        open();
                        return false;
                    }

                    return std::chrono::steady_clock::now() - pending_since <
                           std::chrono::milliseconds(PENDING_OPEN_MS);
                });
                return true;
            }

            pending_open.disconnect();

            active = true;
            input_grab->grab_input(wf::scene::layer::WORKSPACE);
            rebuild_wall();
            state.viewport = ws_rect(current_ws());
            state.progress = 0;
            output->render->add_effect(&pre_frame, wf::OUTPUT_EFFECT_PRE);
        }

        closing = false;
        focus_on_close = nullptr;
        close_asked    = nullptr;
        auto targets = spread_targets();
        for (auto& [view, spread] : targets)
        {
            // the other workspaces come into view already spread
            if (output->wset()->get_view_main_workspace(view).x != current_ws())
            {
                set_spread(view, spread);
            }
        }

        start_animation(card_viewport(current_ws()), 1.0, targets);
        return true;
    }

    void close(wayfire_toplevel_view focus = nullptr)
    {
        pending_open.disconnect();
        if (!active || closing)
        {
            return;
        }

        if (drag_helper->view)
        {
            let_go(true);
        }

        closing = true;
        focus_on_close = focus;
        if (focus)
        {
            /* First the focus, then the animation (GNOME's activateWindow):
             * the window is in front while it grows back, instead of
             * appearing there once everything stands still. */
            auto ws = output->wset()->get_view_main_workspace(focus);
            if (ws != output->wset()->get_current_workspace())
            {
                own_switch = true;
                output->wset()->set_workspace(ws);
                own_switch = false;
            }

            wf::get_core().default_wm->focus_raise_view(focus);
        }

        animate_close();
    }

    void animate_close()
    {
        // the other workspaces stay as they are until they are out of sight
        std::map<wayfire_toplevel_view, spread_t> targets;
        for (int i = 0; i < ws_count(); i++)
        {
            for (auto& v : views_on(i))
            {
                if (i != current_ws())
                {
                    targets[v] = current_spread(v);
                }
            }
        }

        start_animation(ws_rect(current_ws()), 0.0, targets);
    }

    void toggle()
    {
        if (is_active() || pending_open.is_connected())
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
            // what stays in place is not touched (and not drawn again), and
            // the window being dragged belongs to the drag
            if (!(from == to) && (v != drag_helper->view))
            {
                spread_anim[v] = {from, to};
            }
        }

        if (!closing && !animating && spread_anim.empty() && (vp_from == vp_to) && (p_from == p_to))
        {
            return; // everything is in its place already
        }

        drop_close_button();
        anim_ms   = 0;
        anim_last = {};
        animating = true;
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
            close_button_frame();
            return;
        }

        /* The clock starts at the first frame that is drawn and a slow frame
         * moves it by MAX_FRAME_MS at most: opening allocates and renders
         * every workspace's buffer, and with a wall clock the animation was
         * over before that first frame reached the screen (it jumped). */
        auto now = std::chrono::steady_clock::now();
        if (anim_last != std::chrono::steady_clock::time_point{})
        {
            anim_ms += std::min(MAX_FRAME_MS,
                std::chrono::duration<double, std::milli>(now - anim_last).count());
        }

        anim_last = now;
        // 0 ms (Reduced Animations): there at once
        double t = (duration_ms > 0) ? anim_ms / (int)duration_ms : 1.0;
        apply_frame(ease_spring(t));
        if (t >= 1.0)
        {
            animating = false;
            if (closing)
            {
                finalize();
                return;
            }

            // the workspaces wait for the animation to end
            schedule_normalize();
            update_hover();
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
            let_go(true);
        }

        for (auto& v : output->wset()->get_views())
        {
            clear_spread(v);
        }

        active    = false;
        closing   = false;
        animating = false;
        button_pressed = false;
        close_asked    = nullptr;
        drop_close_button();
        input_grab->ungrab_input();
        pointer_inside = false;
        output->deactivate_plugin(&grab_interface);
        output->render->rem_effect(&pre_frame);
        if (wall_node)
        {
            wf::scene::remove_child(wall_node);
            wall_node = nullptr;
        }

        // it has the focus since close(); only when the shell's own window
        // took it along while closing it is given back
        auto now = wf::toplevel_cast(wf::get_core().seat->get_active_view());
        if (focus_on_close && focus_on_close->is_mapped() && !now)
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
        state.radius     = card_mode().radius;
        state.thumbs     = thumbs_rects();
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

        // wall coordinates do not depend on the current workspace: the
        // viewport simply slides from the old card to the new one
        own_switch = true;
        output->wset()->set_workspace({ws, 0});
        own_switch = false;
        start_animation(card_viewport(ws), 1.0, spread_targets());
    }

    /* ---- input -------------------------------------------------------------- */

    wf::pointf_t local_cursor()
    {
        auto c  = wf::get_core().get_cursor_position();
        auto og = output->get_layout_geometry();
        return {c.x - og.x, c.y - og.y};
    }

    /* Scroll by `delta` (either axis): switch one workspace when it adds
     * up to a step. In the overview the cards slide, on the desktop vswitch
     * animates the switch. */
    void scroll(const wlr_pointer_axis_event& ev)
    {
        auto now = std::chrono::steady_clock::now();
        if (now - last_scroll_switch < std::chrono::milliseconds(220))
        {
            scroll_acc = 0;
            return;
        }

        scroll_acc += ev.delta;
        double step = (ev.source == WL_POINTER_AXIS_SOURCE_WHEEL) ? 1.0 : 40.0;
        if (std::abs(scroll_acc) < step)
        {
            return;
        }

        int target = std::clamp(current_ws() + (scroll_acc > 0 ? 1 : -1), 0, ws_count() - 1);
        scroll_acc = 0;
        last_scroll_switch = now;
        if (target == current_ws())
        {
            return;
        }

        if (is_active())
        {
            switch_to(target);
            return;
        }

        wf::workspace_change_request_signal req;
        req.output = output;
        req.old_viewport = output->wset()->get_current_workspace();
        req.new_viewport = {target, req.old_viewport.y};
        req.carried_out  = false;
        output->emit(&req);
        if (!req.carried_out)
        {
            output->wset()->set_workspace(req.new_viewport);
        }
    }

    /* vswitch's keys in the overview: vswitch cannot take the output while
     * the overview holds it, so the cards slide here instead. On the desktop
     * these do nothing and vswitch (same keys) switches. */
    bool switch_by_key(int delta)
    {
        if (!is_active() || closing)
        {
            return false;
        }

        int target = std::clamp(current_ws() + delta, 0, ws_count() - 1);
        if (target != current_ws())
        {
            switch_to(target);
        }

        return true;
    }

    wf::activator_callback on_workspace_left = [=] (auto)
    {
        return switch_by_key(-1);
    };

    wf::activator_callback on_workspace_right = [=] (auto)
    {
        return switch_by_key(1);
    };

    /* Super+scroll on the desktop (the overview has its own grab) */
    wf::axis_callback on_modifier_scroll = [=] (wlr_pointer_axis_event *ev)
    {
        auto cursor = wf::get_core().get_cursor_position();
        if (!(output->get_layout_geometry() & cursor))
        {
            return false;
        }

        if (is_active())
        {
            return false;
        }

        scroll(*ev);
        return true;
    };

    void handle_pointer_axis(const wlr_pointer_axis_event& ev) override
    {
        if (is_active() && !drag_helper->view)
        {
            scroll(ev);
        }
    }

    void handle_pointer_button(const wlr_pointer_button_event& ev) override
    {
        if ((ev.button == BTN_MIDDLE) && is_active() &&
            (ev.state == WL_POINTER_BUTTON_STATE_RELEASED))
        {
            // GNOME: middle-click closes a window in the overview
            auto local = local_cursor();
            auto ws    = workspace_at(local);
            if (ws.has_value() && (*ws == current_ws()))
            {
                if (auto view = wf::find_output_view_at(output, to_current_ws(local)))
                {
                    close_window(view);
                }
            }

            return;
        }

        if ((ev.button != BTN_LEFT) || !is_active())
        {
            return;
        }

        handle_press(local_cursor(), ev.state == WL_POINTER_BUTTON_STATE_PRESSED);
    }

    void handle_pointer_motion(wf::pointf_t position, uint32_t) override
    {
        handle_motion(position);
        update_hover();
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
            close_pressed  = on_close_button(local);
            if (close_pressed)
            {
                return;
            }

            drag_helper->set_pending_drag(wf::get_core().get_cursor_position());
            return;
        }

        if (!button_pressed)
        {
            return;
        }

        button_pressed = false;
        if (std::exchange(close_pressed, false))
        {
            // let go beside it: nothing happens
            if (on_close_button(local))
            {
                close_window(close_view);
            }

            return;
        }

        if (drag_helper->view)
        {
            let_go(false);
            return;
        }

        click(press_position);
    }

    std::optional<int> thumb_at(wf::pointf_t local)
    {
        for (size_t i = 0; i < state.thumbs.size(); i++)
        {
            auto t = state.thumbs[i];
            if ((local.x >= t.x - THUMB_INDICATOR) && (local.x < t.x + t.width + THUMB_INDICATOR) &&
                (local.y >= t.y - THUMB_INDICATOR) && (local.y < t.y + t.height + THUMB_INDICATOR))
            {
                return (int)i;
            }
        }

        return std::nullopt;
    }

    void click(wf::pointf_t local)
    {
        if (auto thumb = thumb_at(local))
        {
            // the workspace we are on: go there (GNOME)
            (*thumb == current_ws()) ? close() : switch_to(*thumb);
            return;
        }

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
        if (!button_pressed)
        {
            return;
        }

        wf::pointf_t to = global;
        if (drag_helper->view)
        {
            drag_helper->handle_motion(to);
            return;
        }

        if (!is_active() || close_pressed || !drag_helper->should_start_pending_drag(to))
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

        /* The drag shows the window itself: it starts at the size and under
         * the point where it was grabbed, then shrinks (on_drag_output_focus). */
        auto spread = current_spread(view);
        spread_anim.erase(view);
        clear_spread(view);
        auto bbox = wf::view_bounding_box_up_to(view, TRANSFORMER_NAME);
        double w  = std::max(1.0, bbox.width * spread.scale), h = std::max(1.0, bbox.height * spread.scale);
        wf::pointf_t relative = {
            (local.x - (bbox.x + bbox.width / 2.0 + spread.tx - w / 2)) / w,
            (local.y - (bbox.y + bbox.height / 2.0 + spread.ty - h / 2)) / h,
        };
        drag_start = std::max(0.02, card_scale() * spread.scale);
        wf::move_drag::drag_options_t opts;
        opts.initial_scale   = 1.0 / drag_start;
        opts.enable_snap_off = false;
        drag_helper->start_drag(view, relative, opts);
        input_grab->set_wants_raw_input(true);
        drag_helper->handle_motion(to);
    }

    /* the size of a dragged window, relative to its own */
    double drag_scale(wayfire_toplevel_view view)
    {
        auto box = view->get_geometry();
        return std::min(drag_start, DRAG_SIZE / std::max({1.0, box.width, box.height}));
    }

    wf::signal::connection_t<wf::move_drag::drag_focus_output_signal> on_drag_output_focus =
        [=] (wf::move_drag::drag_focus_output_signal *ev)
    {
        if ((ev->focus_output == output) && is_active() && drag_helper->view)
        {
            drag_helper->set_scale(1.0 / drag_scale(drag_helper->view), DRAG_ALPHA);
            input_grab->set_wants_raw_input(true);
        }
    };

    /* end the drag, remembering what it looked like */
    void let_go(bool cancelled)
    {
        auto view  = drag_helper->view;
        auto& drop = shared_drop();
        drop.box   = view->get_transformed_node()->get_bounding_box();
        drop.cancelled = cancelled;
        // it may still be shrinking and fading
        double own = std::max(1.0, view->get_geometry().width);
        double now = drop.box.width / own, end = drag_scale(view);
        double t   = (drag_start - end > 0.001) ? (drag_start - now) / (drag_start - end) : 1.0;
        drop.alpha = lerp(1.0, DRAG_ALPHA, std::clamp(t, 0.0, 1.0));
        drag_helper->handle_input_released();
        drop = {};
    }

    /* The window and its dialogs to another workspace. Only the workspace
     * changes: the window keeps its place on the screen. */
    void send_to(wayfire_toplevel_view view, int ws)
    {
        auto wset = output->wset();
        int from  = wset->get_view_main_workspace(view).x;
        if (from == ws)
        {
            return;
        }

        double shift = (ws - from) * output->get_screen_size().width;
        for (auto& v : view->enumerate_views())
        {
            if ((v != view) && ((v->get_output() != output) || (wset->get_view_main_workspace(v).x != from)))
            {
                continue;
            }

            auto g = v->get_pending_geometry();
            wset->move_to_workspace(v, {ws, 0});
            // that leaves a window alone which already reaches into the
            // workspace, and pulls in one that sticks out of the screen
            auto now = v->get_pending_geometry();
            if ((now.x != g.x + shift) || (now.y != g.y))
            {
                v->move(g.x + shift, g.y);
            }
        }
    }

    /* Dropped: on another workspace (its card or its thumbnail) the window
     * goes there, anywhere else it goes back. Where on the card does not
     * matter; the window's own place never changes (as in GNOME Shell). */
    wf::signal::connection_t<wf::move_drag::drag_done_signal> on_drag_done =
        [=] (wf::move_drag::drag_done_signal *ev)
    {
        input_grab->set_wants_raw_input(false);
        button_pressed = false;
        if (!is_active())
        {
            return;
        }

        auto view = ev->main_view;
        auto drop = shared_drop();
        if ((ev->focused_output == output) && view && view->is_mapped())
        {
            auto og = wf::origin(output->get_layout_geometry());
            wf::pointf_t local = {ev->grab_position.x - og.x, ev->grab_position.y - og.y};
            auto thumb  = thumb_at(local);
            auto target = thumb ? thumb : workspace_at(local);
            if (!drop.cancelled)
            {
                if (view->get_output() != output)
                {
                    wf::move_view_to_output(view, output, true);
                }

                if (target)
                {
                    send_to(view, *target);
                }
            }

            // glide from where it was let go; in a thumbnail it is just there
            if ((view->get_output() == output) && (drop.box.width > 0) && (drop.cancelled || !thumb))
            {
                int ws   = output->wset()->get_view_main_workspace(view).x;
                auto bb  = wf::view_bounding_box_up_to(view, TRANSFORMER_NAME);
                auto mid = to_wall({drop.box.x - og.x + drop.box.width / 2.0,
                    drop.box.y - og.y + drop.box.height / 2.0});
                auto size = output->get_screen_size();
                double x  = mid.x - ws_rect(ws).x + (ws - current_ws()) * size.width;
                set_spread(view, {
                        drop.box.width / std::max(0.05, card_scale()) / std::max(1.0, bb.width),
                        x - (bb.x + bb.width / 2.0), mid.y - (bb.y + bb.height / 2.0), drop.alpha});
            }
        }

        // spread what changed; the grid follows after it
        start_animation(card_viewport(current_ws()), 1.0, spread_targets());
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

        // remove the empty workspaces (not the one we are on) that have a
        // kept one after them - used, or the current one: like GNOME, being
        // on the trailing empty workspace while the others empty out leaves
        // just that one
        auto u = used();
        for (int i = count - 2; i >= 0; i--)
        {
            bool later_kept = false;
            for (int j = i + 1; j < count; j++)
            {
                later_kept |= u[j] || (j == cur);
            }

            if (u[i] || (i == cur) || !later_kept)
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
                own_switch = true;
                wset->set_workspace({cur, 0}, {});
                own_switch = false;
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

    wf::signal::connection_t<wf::view_mapped_signal> on_view_mapped = [=] (wf::view_mapped_signal *ev)
    {
        schedule_normalize();
        if (is_active())
        {
            // GNOME: a window that was closed here asks something first
            // ("Save changes?"): go there
            auto dialog = wf::toplevel_cast(ev->view);
            if (dialog && close_asked && (dialog->parent == close_asked))
            {
                close(dialog);
                return;
            }

            start_animation(card_viewport(current_ws()), 1.0, spread_targets());
        }
    };

    wf::signal::connection_t<wf::view_unmapped_signal> on_view_unmapped = [=] (wf::view_unmapped_signal *ev)
    {
        // A window that closes while the overview moves: these are plain
        // pointers, the next frame would write to a window that is gone.
        for (auto it = spread_anim.begin(); it != spread_anim.end();)
        {
            it = (it->first.get() == ev->view.get()) ? spread_anim.erase(it) : std::next(it);
        }

        if (focus_on_close.get() == ev->view.get())
        {
            focus_on_close = nullptr;
        }

        if (close_asked.get() == ev->view.get())
        {
            close_asked = nullptr;
        }

        if (close_view.get() == ev->view.get())
        {
            drop_close_button();
        }

        // the others take its place
        auto toplevel = wf::toplevel_cast(ev->view);
        if (is_active() && toplevel && (toplevel->role == wf::VIEW_ROLE_TOPLEVEL))
        {
            idle_respread.run_once([=] ()
            {
                if (is_active() && !drag_helper->view)
                {
                    start_animation(card_viewport(current_ws()), 1.0, spread_targets());
                }
            });
        }

        schedule_normalize();
    };

    wf::signal::connection_t<wf::view_change_workspace_signal> on_view_change_workspace = [=] (auto)
    {
        schedule_normalize();
    };

    wf::signal::connection_t<wf::workspace_changed_signal> on_workspace_changed = [=] (auto)
    {
        // someone else's switch (a window focused from the dash): go along
        if (active && !own_switch)
        {
            closing ? animate_close() : start_animation(card_viewport(current_ws()), 1.0, spread_targets());
        }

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
        auto mode_from = [] (wf::json_t m, card_mode_t& out)
        {
            out.card = {
                (double)wf::ipc::json_get_int64(m, "x"),
                (double)wf::ipc::json_get_int64(m, "y"),
                (double)wf::ipc::json_get_int64(m, "width"),
                (double)wf::ipc::json_get_int64(m, "height"),
            };
            if (m.has_member("gap") && m["gap"].is_int())
            {
                out.gap = (int)m["gap"];
            }

            if (m.has_member("radius") && m["radius"].is_int())
            {
                out.radius = (int)m["radius"];
            }
        };
        mode_from(data, l.plain);
        l.thumbs = l.plain;
        if (data.has_member("thumbnails") && data["thumbnails"].is_object())
        {
            auto t = data["thumbnails"];
            mode_from(t, l.thumbs);
            l.thumbs_top    = (int)wf::ipc::json_get_int64(t, "top");
            l.thumbs_height = (int)wf::ipc::json_get_int64(t, "size");
        }

        l.from_shell = true;
        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback ipc_set_backdrop = [=] (wf::json_t data)
    {
        auto& b = shared_backdrop();
        std::string path = data.has_member("path") && data["path"].is_string() ?
            (std::string)data["path"] : std::string{};
        if (data.has_member("tint") && data["tint"].is_array() && (data["tint"].size() == 4))
        {
            auto t = data["tint"];
            double c[4];
            for (size_t i = 0; i < 4; i++)
            {
                c[i] = t[i].is_double() ? (double)t[i] : (double)(int64_t)t[i];
            }

            b.tint = wf::color_t{c[0], c[1], c[2], c[3]};
        }

        b.texture = nullptr;
        if (!path.empty())
        {
            auto surface = cairo_image_surface_create_from_png(path.c_str());
            if (cairo_surface_status(surface) != CAIRO_STATUS_SUCCESS)
            {
                cairo_surface_destroy(surface);
                return wf::ipc::json_error("cannot read " + path);
            }

            b.texture = std::make_unique<wf::owned_texture_t>(surface);
            cairo_surface_destroy(surface);
        }

        for (auto& [output, inst] : output_instance)
        {
            output->render->damage_whole();
        }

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
        ipc_repo->register_method("splash-overview/set-backdrop", ipc_set_backdrop);
    }

    void fini() override
    {
        ipc_repo->unregister_method("splash-overview/open");
        ipc_repo->unregister_method("splash-overview/close");
        ipc_repo->unregister_method("splash-overview/toggle");
        ipc_repo->unregister_method("splash-overview/info");
        ipc_repo->unregister_method("splash-overview/set-layout");
        ipc_repo->unregister_method("splash-overview/set-backdrop");
        fini_output_tracking();
        shared_backdrop().texture = nullptr;
        wf::gles::run_in_context_if_gles([&]
        {
            card_program().program.free_resources();
            card_program().compiled = false;
        });
    }
};
} // namespace splash

DECLARE_WAYFIRE_PLUGIN(splash::splash_overview_global_t);
