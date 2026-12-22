/*
 * splash-displays - the monitors of the SplashOS desktop.
 *
 * Settings' Displays page talks to this plugin over IPC. It applies
 * arrangements (through the options of Wayfire's `output:*` sections, so
 * that Wayfire itself does the mode setting), saves them per set of
 * connected monitors, and takes a change back that nobody confirms.
 *
 * It also knows how big the monitors are - from EDID, or as the user says -
 * and where they stand on the desk. With that the pointer moves like over
 * one desk: across an edge it comes out at the same height, also between
 * two 27" monitors with 1080 and 1440 lines, and equally fast
 * (display-geometry.hpp).
 *
 * IPC:
 *   splash-displays/get      {} -> {monitors, primary, mirror, match_scale,
 *                            natural_pointer, pending}
 *   splash-displays/apply    {monitors: [{connector, enabled, width, height,
 *                            refresh, scale, transform, vrr, inches|null,
 *                            x, y}], primary, mirror, match_scale,
 *                            confirm: seconds}
 *                            x, y: millimetres on the desk. With `confirm`
 *                            the change is reverted after that many seconds
 *                            unless splash-displays/confirm comes first.
 *   splash-displays/confirm  {}
 *   splash-displays/revert   {}
 *   splash-displays/set-natural-pointer {enabled}
 *
 * Saved in $XDG_CONFIG_HOME/splashos/displays.json. Monitors nobody
 * arranged yet stand in a row, their middles at one height; modes and
 * scales are then left to wayfire.ini.
 */
#include <wayfire/plugin.hpp>
#include <wayfire/core.hpp>
#include <wayfire/seat.hpp>
#include <wayfire/config-backend.hpp>
#include <wayfire/config/config-manager.hpp>
#include <wayfire/nonstd/json.hpp>
#include <wayfire/nonstd/wlroots-full.hpp>
#include <wayfire/option-wrapper.hpp>
#include <wayfire/output.hpp>
#include <wayfire/output-layout.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/util.hpp>
#include <wayfire/util/log.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>

#include "display-geometry.hpp"

#include <filesystem>
#include <fstream>
#include <map>
#include <set>
#include <sstream>

/* wlroots' header for this includes a generated one that Wayfire does not
 * install */
extern "C" struct wlr_pointer_constraint_v1 *wlr_pointer_constraints_v1_constraint_for_surface(
    struct wlr_pointer_constraints_v1*, struct wlr_surface*, struct wlr_seat*);

namespace splash
{
static constexpr int TRANSFORMS = 8;
static const char *const TRANSFORM_NAMES[TRANSFORMS] = {
    "normal", "90", "180", "270", "flipped", "90_flipped", "180_flipped", "270_flipped",
};

struct monitor_t
{
    std::string connector;
    bool enabled = true;
    int width = 0, height = 0, refresh = 0; // refresh: mHz
    double scale  = 1;
    int transform = 0;
    bool vrr = false;
    double x = 0, y = 0; // mm
};

struct layout_t
{
    std::vector<monitor_t> monitors;
    std::string primary; // connector
    bool mirror = false;
    /** kept for Settings: it works out the scales */
    bool match_scale = false;

    monitor_t *find(const std::string& connector)
    {
        for (auto& m : monitors)
        {
            if (m.connector == connector)
            {
                return &m;
            }
        }

        return nullptr;
    }
};

struct state_t
{
    layout_t layout;
    /** diagonals the user set, by model */
    std::map<std::string, double> inches;
    bool natural_pointer = true;
};

/* ---- JSON ------------------------------------------------------------------------ */

static double number(const wf::json_reference_t& o, const char *key, double fallback)
{
    return o.has_member(key) && o[key].is_double() ? o[key].as_double() : fallback;
}

static bool boolean(const wf::json_reference_t& o, const char *key, bool fallback)
{
    return o.has_member(key) && o[key].is_bool() ? o[key].as_bool() : fallback;
}

static std::string text(const wf::json_reference_t& o, const char *key, std::string fallback = "")
{
    return o.has_member(key) && o[key].is_string() ? o[key].as_string() : fallback;
}

static int transform_from(const std::string& name)
{
    for (int i = 0; i < TRANSFORMS; i++)
    {
        if (name == TRANSFORM_NAMES[i])
        {
            return i;
        }
    }

    return 0;
}

/* ---- what monitors are ------------------------------------------------------------ */

static std::string or_empty(const char *s)
{
    return s ? s : "";
}

/** Make and model: monitors of one model have one size. */
static std::string model_id(wlr_output *o)
{
    auto make = or_empty(o->make), model = or_empty(o->model);
    if (make.empty() && model.empty())
    {
        return or_empty(o->name);
    }

    return make + "|" + model;
}

static bool is_builtin(wlr_output *o)
{
    auto name = or_empty(o->name);
    return (name.rfind("eDP", 0) == 0) || (name.rfind("LVDS", 0) == 0) || (name.rfind("DSI", 0) == 0);
}

/** The mode a monitor asks for; the one Wayfire takes for "auto". */
static wlr_output_mode native_mode(wlr_output *o)
{
    wlr_output_mode *mode;
    wl_list_for_each(mode, &o->modes, link)
    {
        if (mode->preferred)
        {
            return *mode;
        }
    }

    if (!wl_list_empty(&o->modes))
    {
        return *wl_container_of(o->modes.prev, mode, link);
    }

    wlr_output_mode any{};
    any.width   = o->width > 0 ? o->width : 1200;
    any.height  = o->height > 0 ? o->height : 720;
    any.refresh = o->refresh;
    return any;
}

static bool has_mode(wlr_output *o, int width, int height)
{
    wlr_output_mode *mode;
    wl_list_for_each(mode, &o->modes, link)
    {
        if ((mode->width == width) && (mode->height == height))
        {
            return true;
        }
    }

    /* without a list (headless, nested) any mode goes */
    return wl_list_empty(&o->modes);
}

struct physical_t
{
    vec_t mm; // of the panel, not rotated
    bool known; // by the monitor or the user
};

/** What the monitor says itself. */
static physical_t reported_size(wlr_output *o)
{
    auto native = native_mode(o);
    if (plausible_size(o->phys_width, o->phys_height, native.width, native.height))
    {
        return {{(double)o->phys_width, (double)o->phys_height}, true};
    }

    /* as if it had 96 pixels per inch */
    double inches = std::hypot(native.width, native.height) / 96;
    return {size_from_diagonal(inches, native.width, native.height), false};
}

static wf::output_configuration_t outputs()
{
    return wf::get_core().output_layout->get_current_configuration();
}

static std::string config_file()
{
    auto home = or_empty(getenv("XDG_CONFIG_HOME"));
    if (home.empty())
    {
        home = or_empty(getenv("HOME")) + "/.config";
    }

    return home + "/splashos/displays.json";
}

class splash_displays_t : public wf::plugin_interface_t
{
    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;

    state_t state;
    /** the state to go back to while a change waits to be confirmed */
    std::optional<state_t> before;
    wf::wl_timer<false> revert_timer;
    /** arranged by the user (or a file), not by default */
    bool arranged = false;
    /** ... before the change that waits */
    bool arranged_before = false;

    /** layouts of all sets of monitors ever arranged, as saved */
    wf::json_t saved = wf::json_t::array();

    /** the connected monitors `state` is about: connector -> identity */
    std::map<std::string, std::string> connected;
    /** the options changed here -> what they were */
    std::map<std::string, std::string> original;

    std::vector<screen_t> screens;
    size_t primary_screen = 0;

    wf::wl_idle_call idle_sync;
    wf::wl_listener_wrapper on_new_output;

    /* ---- identity and size ---- */

    /** connector -> make, model and serial; the connector too for twins */
    static std::map<std::string, std::string> identities()
    {
        std::map<std::string, std::string> ids;
        std::map<std::string, int> count;
        auto config = outputs();
        for (auto& [o, _] : config)
        {
            auto id = model_id(o) + "|" + or_empty(o->serial);
            ids[o->name] = id;
            count[id]++;
        }

        for (auto& [connector, id] : ids)
        {
            if (count[id] > 1)
            {
                id += "|" + connector;
            }
        }

        return ids;
    }

    static wlr_output *handle_of(const std::string& connector)
    {
        for (auto& [o, _] : outputs())
        {
            if (connector == o->name)
            {
                return o;
            }
        }

        return nullptr;
    }

    physical_t size_of(wlr_output *o) const
    {
        auto it = state.inches.find(model_id(o));
        if (it != state.inches.end())
        {
            auto native = native_mode(o);
            return {size_from_diagonal(it->second, native.width, native.height), true};
        }

        return reported_size(o);
    }

    /** As it stands on the desk (rotated). */
    vec_t standing_size(const monitor_t& m) const
    {
        auto o = handle_of(m.connector);
        vec_t mm = o ? size_of(o).mm : vec_t{500, 300};
        return m.transform & 1 ? vec_t{mm.y, mm.x} : mm;
    }

    /** Logical pixels, computed like wlr_output_effective_resolution(). */
    static vec_t logical_size(const monitor_t& m)
    {
        int w = m.transform & 1 ? m.height : m.width;
        int h = m.transform & 1 ? m.width : m.height;
        w /= (float)m.scale;
        h /= (float)m.scale;
        return {(double)w, (double)h};
    }

    /* ---- the state of the compositor ---- */

    /** Take over what the outputs are set to; positions stay as they are. */
    void capture()
    {
        layout_t next;
        next.primary = state.layout.primary;
        next.match_scale = state.layout.match_scale;
        for (auto& [o, st] : outputs())
        {
            monitor_t m;
            if (auto old = state.layout.find(o->name))
            {
                m = *old;
            }

            m.connector = o->name;
            m.enabled   = st.source != wf::OUTPUT_IMAGE_SOURCE_NONE;
            if (st.source == wf::OUTPUT_IMAGE_SOURCE_MIRROR)
            {
                next.mirror  = true;
                next.primary = st.mirror_from;
            } else if (m.enabled)
            {
                m.width   = o->width > 0 ? o->width : st.mode.width;
                m.height  = o->height > 0 ? o->height : st.mode.height;
                m.refresh = o->refresh > 0 ? o->refresh : st.mode.refresh;
                m.scale   = st.scale;
                m.transform = st.transform;
                m.vrr = st.vrr;
            }

            if (m.width <= 0)
            {
                auto native = native_mode(o);
                m.width   = native.width;
                m.height  = native.height;
                m.refresh = native.refresh;
            }

            next.monitors.push_back(m);
        }

        state.layout = next;
        choose_primary();
    }

    /** The primary has to be a monitor that is on. */
    void choose_primary()
    {
        auto& l = state.layout;
        auto p  = l.find(l.primary);
        if (p && p->enabled)
        {
            return;
        }

        /* the laptop's own, else the one Wayfire had first */
        l.primary = "";
        uint32_t first = UINT32_MAX;
        for (auto& m : l.monitors)
        {
            auto o = handle_of(m.connector);
            if (!m.enabled || !o)
            {
                continue;
            }

            auto wo     = wf::get_core().output_layout->find_output(o);
            uint32_t id = is_builtin(o) ? 0 : (wo ? wo->get_id() + 1 : UINT32_MAX - 1);
            if (id < first)
            {
                first     = id;
                l.primary = m.connector;
            }
        }
    }

    std::vector<monitor_t*> enabled_monitors()
    {
        std::vector<monitor_t*> r;
        for (auto& m : state.layout.monitors)
        {
            if (m.enabled)
            {
                r.push_back(&m);
            }
        }

        return r;
    }

    size_t index_of_primary(const std::vector<monitor_t*>& list) const
    {
        for (size_t i = 0; i < list.size(); i++)
        {
            if (list[i]->connector == state.layout.primary)
            {
                return i;
            }
        }

        return 0;
    }

    /** Monitors that are off wait at the right end. */
    void park_disabled()
    {
        double x = 0;
        for (auto m : enabled_monitors())
        {
            x = std::max(x, m->x + standing_size(*m).x);
        }

        for (auto& m : state.layout.monitors)
        {
            if (!m.enabled)
            {
                m.x = x;
                m.y = 0;
                x  += standing_size(m).x;
            }
        }
    }

    /** Close gaps and overlaps on the desk (sizes may have changed). */
    void settle()
    {
        auto list = enabled_monitors();
        std::vector<rect_t> from;
        std::vector<vec_t> sizes;
        for (auto m : list)
        {
            auto mm = standing_size(*m);
            from.push_back({m->x, m->y, mm.x, mm.y});
            sizes.push_back(mm);
        }

        auto to = arrange_like(from, sizes, index_of_primary(list), false);
        for (size_t i = 0; i < list.size(); i++)
        {
            list[i]->x = to[i].x;
            list[i]->y = to[i].y;
        }

        park_disabled();
    }

    /** Pixel positions for how the monitors stand. */
    std::vector<rect_t> pixel_layout(const std::vector<monitor_t*>& list) const
    {
        std::vector<rect_t> from;
        std::vector<vec_t> sizes;
        for (auto m : list)
        {
            auto mm = standing_size(*m);
            from.push_back({m->x, m->y, mm.x, mm.y});
            sizes.push_back(logical_size(*m));
        }

        return arrange_like(from, sizes, index_of_primary(list), true);
    }

    /* ---- Wayfire's options ---- */

    bool set_option(const std::string& name, const std::string& value)
    {
        auto opt = wf::get_core().config->get_option(name);
        if (!opt)
        {
            return false;
        }

        original.try_emplace(name, opt->get_value_str());
        auto old = opt->get_value_str();
        if (!opt->set_value_str(value))
        {
            LOGE("splash-displays: ", name, " does not take ", value);
            return false;
        }

        /* a reload of wayfire.ini leaves it alone */
        opt->set_locked(true);
        return opt->get_value_str() != old;
    }

    bool restore_options()
    {
        bool changed = false;
        for (auto& [name, value] : original)
        {
            if (auto opt = wf::get_core().config->get_option(name))
            {
                changed |= opt->get_value_str() != value;
                opt->set_locked(false);
                opt->set_value_str(value);
            }
        }

        original.clear();
        return changed;
    }

    template<class T>
    static T option(const std::string& name)
    {
        return wf::option_wrapper_t<T>(name);
    }

    /**
     * Apply the options of all outputs, like Wayfire does when its file
     * changed. Not by sending reload_config_signal: that frees the cursor
     * theme, which wlroots still uses when the scale of an output changes
     * in the same go (Wayfire 0.10.1).
     */
    static void reconfigure()
    {
        wf::output_configuration_t config;
        for (auto& [o, _] : outputs())
        {
            auto s = section(o->name);
            wf::output_state_t st;
            st.position = option<wf::output_config::position_t>(s + "/position");
            st.mode     = native_mode(o);
            auto mode = option<wf::output_config::mode_t>(s + "/mode");
            switch (mode.get_type())
            {
              case wf::output_config::MODE_OFF:
                st.source = wf::OUTPUT_IMAGE_SOURCE_NONE;
                config[o] = st;
                continue;

              case wf::output_config::MODE_MIRROR:
                st.source = wf::OUTPUT_IMAGE_SOURCE_MIRROR;
                st.mirror_from = mode.get_mirror_from();
                break;

              case wf::output_config::MODE_RESOLUTION:
                st.source = wf::OUTPUT_IMAGE_SOURCE_SELF;
                if (has_mode(o, mode.get_width(), mode.get_height()))
                {
                    st.mode.width   = mode.get_width();
                    st.mode.height  = mode.get_height();
                    st.mode.refresh = mode.get_refresh();
                }

                break;

              case wf::output_config::MODE_AUTO:
                st.source = wf::OUTPUT_IMAGE_SOURCE_SELF;
                break;
            }

            st.scale     = option<double>(s + "/scale");
            st.transform = (wl_output_transform)transform_from(option<std::string>(s + "/transform"));
            st.vrr   = option<bool>(s + "/vrr");
            st.depth = option<int>(s + "/depth");
            config[o] = st;
        }

        wf::get_core().output_layout->apply_configuration(config);
    }

    static std::string section(const std::string& connector)
    {
        /* makes the section when there is none */
        return wf::get_core().config_backend->get_output_section(handle_of(connector))->get_name();
    }

    static std::string mode_string(const monitor_t& m)
    {
        auto o = handle_of(m.connector);
        auto native = native_mode(o);
        /* the monitor's own mode by name: a VM's follows its window */
        if (!wl_list_empty(&o->modes) && (native.width == m.width) && (native.height == m.height) &&
            ((native.refresh == m.refresh) || (m.refresh == 0)))
        {
            return "auto";
        }

        auto mode = std::to_string(m.width) + "x" + std::to_string(m.height);
        return m.refresh > 0 ? mode + "@" + std::to_string(m.refresh) : mode;
    }

    static std::string decimal(double v)
    {
        std::ostringstream s;
        s.imbue(std::locale::classic());
        s.precision(9);
        s << v;
        return s.str();
    }

    bool set_positions()
    {
        bool changed = false;
        auto list    = enabled_monitors();
        auto px = pixel_layout(list);
        for (size_t i = 0; i < list.size(); i++)
        {
            changed |= set_option(section(list[i]->connector) + "/position",
                std::to_string((int)px[i].x) + ", " + std::to_string((int)px[i].y));
        }

        return changed;
    }

    /** Make the compositor do what `state` says. */
    void apply()
    {
        choose_primary();
        settle();
        auto& l = state.layout;
        bool changed = false;
        for (auto& m : l.monitors)
        {
            auto s = section(m.connector);
            if (!m.enabled)
            {
                changed |= set_option(s + "/mode", "off");
                continue;
            }

            if (l.mirror && (m.connector != l.primary))
            {
                changed |= set_option(s + "/mode", "mirror " + l.primary);
                continue;
            }

            changed |= set_option(s + "/mode", mode_string(m));
            changed |= set_option(s + "/scale", decimal(m.scale));
            changed |= set_option(s + "/transform", TRANSFORM_NAMES[m.transform]);
            changed |= set_option(s + "/vrr", m.vrr ? "true" : "false");
        }

        if (l.mirror)
        {
            changed |= set_option(section(l.primary) + "/position", "0, 0");
        } else
        {
            changed |= set_positions();
        }

        if (changed)
        {
            reconfigure();
        }

        rebuild_screens();
    }

    /* ---- the file ---- */

    static std::set<std::string> ids_of(const wf::json_reference_t& layout)
    {
        std::set<std::string> ids;
        if (layout.is_object() && layout.has_member("monitors") && layout["monitors"].is_object())
        {
            for (auto& id : layout["monitors"].get_member_names())
            {
                ids.insert(id);
            }
        }

        return ids;
    }

    std::set<std::string> connected_ids() const
    {
        std::set<std::string> ids;
        for (auto& [_, id] : connected)
        {
            ids.insert(id);
        }

        return ids;
    }

    void read_file()
    {
        std::ifstream in(config_file());
        if (!in)
        {
            return;
        }

        std::stringstream content;
        content << in.rdbuf();
        wf::json_t file;
        auto error = wf::json_t::parse_string(content.str(), file);
        if (error || !file.is_object())
        {
            LOGE("splash-displays: cannot read ", config_file(), ": ", error.value_or("not an object"));
            return;
        }

        state.natural_pointer = boolean(file, "natural_pointer", true);
        if (file.has_member("inches") && file["inches"].is_object())
        {
            wf::json_t inches = file["inches"];
            for (auto& model : inches.get_member_names())
            {
                double v = number(inches, model.c_str(), 0);
                if ((v >= 3) && (v <= 200))
                {
                    state.inches[model] = v;
                }
            }
        }

        if (file.has_member("layouts") && file["layouts"].is_array())
        {
            saved = file["layouts"];
        }
    }

    void write_file()
    {
        if (arranged)
        {
            wf::json_t entry;
            entry["primary"] = connected[state.layout.primary];
            entry["mirror"]  = state.layout.mirror;
            entry["match_scale"] = state.layout.match_scale;
            wf::json_t monitors;
            for (auto& m : state.layout.monitors)
            {
                if (!connected.count(m.connector))
                {
                    continue;
                }

                wf::json_t j;
                j["enabled"] = m.enabled;
                j["mode"]    = mode_string(m);
                j["scale"]   = m.scale;
                j["transform"] = TRANSFORM_NAMES[m.transform];
                j["vrr"] = m.vrr;
                j["x"]   = m.x;
                j["y"]   = m.y;
                monitors[connected[m.connector]] = j;
            }

            entry["monitors"] = monitors;
            auto next = wf::json_t::array();
            next.append(entry);
            for (size_t i = 0; i < saved.size(); i++)
            {
                if (ids_of(saved[i]) != connected_ids())
                {
                    next.append(saved[i]);
                }
            }

            saved = next;
        }

        wf::json_t file;
        file["natural_pointer"] = state.natural_pointer;
        wf::json_t inches;
        for (auto& [model, v] : state.inches)
        {
            inches[model] = v;
        }

        if (!state.inches.empty())
        {
            file["inches"] = inches;
        }

        file["layouts"] = saved;

        std::error_code ec;
        std::filesystem::path path = config_file();
        std::filesystem::create_directories(path.parent_path(), ec);
        auto tmp = path.string() + ".new";
        {
            std::ofstream out(tmp, std::ios::trunc);
            out << file.serialize() << "\n";
            out.close();
            if (!out)
            {
                LOGE("splash-displays: cannot write ", tmp);
                return;
            }
        }

        std::filesystem::rename(tmp, path, ec);
        if (ec)
        {
            LOGE("splash-displays: cannot write ", path.string(), ": ", ec.message());
        }
    }

    /** The saved layout of the connected monitors into `state`. */
    bool load_saved()
    {
        for (size_t i = 0; i < saved.size(); i++)
        {
            if (ids_of(saved[i]) != connected_ids())
            {
                continue;
            }

            wf::json_t entry = saved[i];
            auto& l = state.layout;
            l.mirror = boolean(entry, "mirror", false);
            l.match_scale = boolean(entry, "match_scale", false);
            l.primary     = "";
            bool any = false;
            for (auto& m : l.monitors)
            {
                auto id = connected[m.connector];
                wf::json_t j = entry["monitors"][id];
                m.enabled = boolean(j, "enabled", true);
                any |= m.enabled;
                auto native = native_mode(handle_of(m.connector));
                m.width   = native.width;
                m.height  = native.height;
                m.refresh = native.refresh;
                int w, h, r = 0;
                if ((sscanf(text(j, "mode").c_str(), "%dx%d@%d", &w, &h, &r) >= 2) && (w > 0) && (h > 0))
                {
                    m.width   = w;
                    m.height  = h;
                    m.refresh = r;
                }

                m.scale     = std::clamp(number(j, "scale", 1), 0.5, 4.0);
                m.transform = transform_from(text(j, "transform"));
                m.vrr = boolean(j, "vrr", false);
                m.x   = number(j, "x", 0);
                m.y   = number(j, "y", 0);
                if (id == text(entry, "primary"))
                {
                    l.primary = m.connector;
                }
            }

            return any;
        }

        return false;
    }

    /* ---- following what happens ---- */

    /** Nobody arranged these monitors: a row, unless wayfire.ini says where
     * they are. */
    void arrange_by_default()
    {
        auto list = enabled_monitors();
        std::vector<vec_t> sizes;
        std::vector<rect_t> px;
        bool automatic = true;
        auto config    = outputs();
        std::stable_sort(list.begin(), list.end(), [&] (monitor_t *a, monitor_t *b)
        {
            auto wa = wf::get_core().output_layout->find_output(handle_of(a->connector));
            auto wb = wf::get_core().output_layout->find_output(handle_of(b->connector));
            return wa && wb && (wa->get_layout_geometry().x < wb->get_layout_geometry().x);
        });
        for (auto m : list)
        {
            auto o  = handle_of(m->connector);
            auto wo = wf::get_core().output_layout->find_output(o);
            auto g  = wo ? wo->get_layout_geometry() : wf::geometry_t{0, 0, 1, 1};
            automatic &= config[o].position.is_automatic_position();
            sizes.push_back(standing_size(*m));
            px.push_back({(double)g.x, (double)g.y, (double)g.width, (double)g.height});
        }

        auto mm = automatic ? row(sizes) : arrange_like(px, sizes, 0, false);
        for (size_t i = 0; i < list.size(); i++)
        {
            list[i]->x = mm[i].x;
            list[i]->y = mm[i].y;
        }

        park_disabled();
        if (automatic && !state.layout.mirror && (list.size() > 1) && set_positions())
        {
            reconfigure();
        }
    }

    void sync()
    {
        auto now = identities();
        if (now.empty())
        {
            /* everything unplugged */
            connected.clear();
            screens.clear();
            return;
        }

        auto primary = state.layout.primary;
        if (now == connected)
        {
            /* the same monitors: a mode changed, or another tool did it */
            capture();
            rebuild_screens();
        } else
        {
            bool first = connected.empty();
            before.reset();
            revert_timer.disconnect();
            connected = now;
            if (restore_options())
            {
                reconfigure();
            }

            state.layout = {};
            capture();
            arranged = load_saved();
            if (arranged)
            {
                apply();
            } else
            {
                state.layout = {};
                capture();
                arrange_by_default();
                rebuild_screens();
            }

            if (first)
            {
                /* the shell is not up yet, it asks when it starts */
                return;
            }
        }

        tell_shell(primary);
    }

    /** The top bar follows the primary monitor. */
    void tell_shell(const std::string& old_primary)
    {
        if (state.layout.primary != old_primary)
        {
            wf::get_core().run("splash-shell --displays-changed");
        }
    }

    wf::signal::connection_t<wf::output_layout_configuration_changed_signal> on_layout_changed =
        [=] (auto)
    {
        idle_sync.run_once();
    };

    /* ---- the pointer ---- */

    void rebuild_screens()
    {
        screens.clear();
        primary_screen = 0;
        for (auto m : enabled_monitors())
        {
            auto wo = wf::get_core().output_layout->find_output(handle_of(m->connector));
            if (!wo)
            {
                continue; // a mirror
            }

            auto g  = wo->get_layout_geometry();
            auto mm = standing_size(*m);
            if (m->connector == state.layout.primary)
            {
                primary_screen = screens.size();
            }

            screens.push_back({
                {(double)g.x, (double)g.y, (double)g.width, (double)g.height},
                {m->x, m->y, mm.x, mm.y},
            });
        }
    }

    wf::signal::connection_t<wf::input_event_signal<wlr_pointer_motion_event>> on_motion =
        [=] (wf::input_event_signal<wlr_pointer_motion_event> *ev)
    {
        if (!state.natural_pointer || (screens.size() < 2))
        {
            return;
        }

        /* games and the like that hold the pointer get it as it is */
        auto seat    = wf::get_core().get_current_seat();
        auto surface = seat->pointer_state.focused_surface;
        if (surface && wlr_pointer_constraints_v1_constraint_for_surface(
            wf::get_core().protocols.pointer_constraints, surface, seat))
        {
            return;
        }

        auto pos = wf::get_core().get_cursor_position();
        double f = 1;
        for (auto& s : screens)
        {
            if (s.px.contains(pos.x, pos.y))
            {
                f = speed_factor(s, screens[primary_screen]);
            }
        }

        auto to = move_pointer(screens, {pos.x, pos.y}, {ev->event->delta_x * f, ev->event->delta_y * f});
        if (to)
        {
            ev->event->delta_x = to->x - pos.x;
            ev->event->delta_y = to->y - pos.y;
        }
    };

    /* ---- IPC ---- */

    static wf::json_t mode_json(int width, int height, int refresh)
    {
        wf::json_t j;
        j["width"]   = width;
        j["height"]  = height;
        j["refresh"] = refresh;
        return j;
    }

    static double diagonal(vec_t mm)
    {
        return std::hypot(mm.x, mm.y) / MM_PER_INCH;
    }

    wf::ipc::method_callback ipc_get = [=] (wf::json_t)
    {
        auto response = wf::ipc::json_ok();
        response["natural_pointer"] = state.natural_pointer;
        response["primary"] = state.layout.primary;
        response["mirror"]  = state.layout.mirror;
        response["match_scale"] = state.layout.match_scale;
        response["pending"]     = before.has_value();
        auto list = wf::json_t::array();
        for (auto& m : state.layout.monitors)
        {
            auto o = handle_of(m.connector);
            if (!o)
            {
                continue;
            }

            wf::json_t j;
            j["connector"] = m.connector;
            j["make"]      = or_empty(o->make);
            j["model"]     = or_empty(o->model);
            j["serial"]    = or_empty(o->serial);
            j["builtin"]   = is_builtin(o);
            j["enabled"]   = m.enabled;
            j["width"]     = m.width;
            j["height"]    = m.height;
            j["refresh"]   = m.refresh;
            j["scale"]     = m.scale;
            j["transform"] = TRANSFORM_NAMES[m.transform];
            j["vrr"] = m.vrr;
            j["vrr_supported"] = o->adaptive_sync_supported;
            j["x"] = m.x;
            j["y"] = m.y;

            auto reported = reported_size(o);
            auto native   = native_mode(o);
            j["native"] = mode_json(native.width, native.height, native.refresh);
            /* what the monitor says; null when it does not know */
            /* not json_t(double): it calls itself forever (Wayfire 0.10.1) */
            j["reported_inches"] = wf::json_t::null();
            if (reported.known)
            {
                j["reported_inches"] = diagonal(reported.mm);
            }

            j["assumed_inches"]  = diagonal(reported.mm);
            auto custom = state.inches.find(model_id(o));
            j["inches"] = wf::json_t::null();
            if (custom != state.inches.end())
            {
                j["inches"] = custom->second;
            }

            auto modes = wf::json_t::array();
            wlr_output_mode *mode;
            wl_list_for_each(mode, &o->modes, link)
            {
                modes.append(mode_json(mode->width, mode->height, mode->refresh));
            }

            j["modes"] = modes;
            if (auto wo = wf::get_core().output_layout->find_output(o))
            {
                j["geometry"] = wf::ipc::geometry_to_json(wo->get_layout_geometry());
            }

            list.append(j);
        }

        response["monitors"] = list;
        return response;
    };

    wf::ipc::method_callback ipc_apply = [=] (wf::json_t data)
    {
        if (!data.has_member("monitors") || !data["monitors"].is_array())
        {
            return wf::ipc::json_error("no monitors");
        }

        auto next = state;
        auto& l   = next.layout;
        l.primary = text(data, "primary", l.primary);
        l.mirror  = boolean(data, "mirror", false);
        l.match_scale = boolean(data, "match_scale", false);
        wf::json_t list = data["monitors"];
        for (size_t i = 0; i < list.size(); i++)
        {
            wf::json_t j = list[i];
            auto m = l.find(text(j, "connector"));
            auto o = m ? handle_of(m->connector) : nullptr;
            if (!o)
            {
                return wf::ipc::json_error("no monitor " + text(j, "connector"));
            }

            m->enabled = boolean(j, "enabled", m->enabled);
            m->width   = number(j, "width", m->width);
            m->height  = number(j, "height", m->height);
            m->refresh = number(j, "refresh", m->refresh);
            m->scale   = number(j, "scale", m->scale);
            m->transform = transform_from(text(j, "transform", TRANSFORM_NAMES[m->transform]));
            m->vrr = boolean(j, "vrr", m->vrr);
            m->x   = number(j, "x", m->x);
            m->y   = number(j, "y", m->y);
            if ((m->width <= 0) || (m->height <= 0) || !(m->scale >= 0.5) || !(m->scale <= 4))
            {
                return wf::ipc::json_error("bad mode or scale for " + m->connector);
            }

            if (j.has_member("inches"))
            {
                double inches = number(j, "inches", 0);
                if (j["inches"].is_null())
                {
                    next.inches.erase(model_id(o));
                } else if ((inches >= 3) && (inches <= 200))
                {
                    next.inches[model_id(o)] = inches;
                } else
                {
                    return wf::ipc::json_error("bad size for " + m->connector);
                }
            }
        }

        bool any = std::any_of(l.monitors.begin(), l.monitors.end(), [] (auto& m) { return m.enabled; });
        if (!any)
        {
            return wf::ipc::json_error("one monitor has to stay on");
        }

        /* a second change before the first is confirmed: back to the start */
        auto old = before.value_or(state);
        auto old_primary = state.layout.primary;
        state = next;
        int seconds = number(data, "confirm", 0);
        bool was_arranged = arranged;
        apply();
        tell_shell(old_primary);
        if (seconds > 0)
        {
            if (!before)
            {
                arranged_before = was_arranged;
            }

            before = old;
            revert_timer.set_timeout(std::min(seconds, 120) * 1000, [=] () { revert(); });
        } else
        {
            keep();
        }

        return wf::ipc::json_ok();
    };

    void keep()
    {
        before.reset();
        revert_timer.disconnect();
        arranged = true;
        write_file();
    }

    void revert()
    {
        revert_timer.disconnect();
        if (!before)
        {
            return;
        }

        auto primary = state.layout.primary;
        state = *before;
        before.reset();
        arranged = arranged_before;
        apply();
        tell_shell(primary);
    }

    wf::ipc::method_callback ipc_confirm = [=] (wf::json_t)
    {
        if (!before)
        {
            return wf::ipc::json_error("nothing to confirm");
        }

        keep();
        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback ipc_revert = [=] (wf::json_t)
    {
        revert();
        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback ipc_natural_pointer = [=] (wf::json_t data)
    {
        state.natural_pointer = wf::ipc::json_get_bool(data, "enabled");
        if (before)
        {
            /* saved with the rest, or not at all */
            before->natural_pointer = state.natural_pointer;
        } else
        {
            write_file();
        }

        return wf::ipc::json_ok();
    };

  public:
    void init() override
    {
        read_file();
        ipc_repo->register_method("splash-displays/get", ipc_get);
        ipc_repo->register_method("splash-displays/apply", ipc_apply);
        ipc_repo->register_method("splash-displays/confirm", ipc_confirm);
        ipc_repo->register_method("splash-displays/revert", ipc_revert);
        ipc_repo->register_method("splash-displays/set-natural-pointer", ipc_natural_pointer);
        /* once: sync() causes layout changes, which must not replace the
         * callback it is running in */
        idle_sync.set_callback([=] () { sync(); });
        wf::get_core().output_layout->connect(&on_layout_changed);
        wf::get_core().connect(&on_motion);
        /* a monitor that is off or mirrored does not change the layout */
        on_new_output.set_callback([=] (void*)
        {
            idle_sync.run_once();
        });
        on_new_output.connect(&wf::get_core().backend->events.new_output);
        /* before the first frame */
        sync();
    }

    void fini() override
    {
        ipc_repo->unregister_method("splash-displays/get");
        ipc_repo->unregister_method("splash-displays/apply");
        ipc_repo->unregister_method("splash-displays/confirm");
        ipc_repo->unregister_method("splash-displays/revert");
        ipc_repo->unregister_method("splash-displays/set-natural-pointer");
        on_new_output.disconnect();
        on_layout_changed.disconnect();
        on_motion.disconnect();
        idle_sync.disconnect();
        revert_timer.disconnect();
    }

    bool is_unloadable() override
    {
        return false;
    }
};
} // namespace splash

DECLARE_WAYFIRE_PLUGIN(splash::splash_displays_t);
