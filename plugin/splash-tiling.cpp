/*
 * splash-tiling: windows share the screen instead of lying over each other
 * (Settings > Desktop, the quick settings). The first window of a workspace
 * has one half, the others share the other half (tiling-layout.hpp).
 *
 * Wayfire's simple-tile forgets its layout whenever the number of workspaces
 * changes, and splash-overview does that all the time. Here nothing is kept
 * but the order of the windows and their sizes: after anything that changed,
 * the places are worked out again.
 *
 * Not tiled: dialogs, windows of one size, always on top, on all workspaces,
 * and what the user let go (Super+T, the menu of the maximize button). They
 * lie above the others. A window that is maximized fills its workspace until
 * another one is used.
 *
 * splash-shell sets splash-tiling/enabled over IPC.
 */
#include <wayfire/bindings-repository.hpp>
#include <wayfire/config/config-manager.hpp>
#include <wayfire/core.hpp>
#include <wayfire/option-wrapper.hpp>
#include <wayfire/output.hpp>
#include <wayfire/output-layout.hpp>
#include <wayfire/per-output-plugin.hpp>
#include <wayfire/plugin.hpp>
#include <wayfire/seat.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/toplevel-view.hpp>
#include <wayfire/util.hpp>
#include <wayfire/view-helpers.hpp>
#include <wayfire/window-manager.hpp>
#include <wayfire/workarea.hpp>
#include <wayfire/workspace-set.hpp>
#include <wayfire/plugins/common/move-drag-interface.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/wm-actions-signals.hpp>

#include "splash-tiling.hpp"
#include "tiling-layout.hpp"

#include <algorithm>
#include <map>
#include <optional>
#include <set>

namespace splash
{
using tiling::rect_t;

/** What is known of a window. */
struct tile_t : public wf::custom_data_t
{
    uint64_t order = 0;
    /** The windows it was tiled with; 0: not yet. */
    uint64_t group = 0;
    /** The workspace it is on. */
    wf::point_t ws = {0, 0};
    double weight = 1;
    /** The user let it go. */
    bool floating = false;
    bool filled   = false;
    /** Its place, on its workspace. None: it is not tiled now. */
    std::optional<rect_t> place;
    /** Where it was before, on its workspace. */
    std::optional<wf::geometry_t> before;
};

class splash_tiling_t : public wf::plugin_interface_t, public wf::per_output_tracker_mixin_t<>
{
    wf::option_wrapper_t<bool> enabled{"splash-tiling/enabled"};
    wf::option_wrapper_t<int> gap{"splash-tiling/gap"};
    wf::shared_data::ref_ptr_t<wf::move_drag::core_drag_t> drag;
    wf::plugin_activation_data_t grab_interface = {
        .name = "splash-tiling",
        .capabilities = wf::CAPABILITY_MANAGE_DESKTOP,
    };

    bool on = false;
    uint64_t counter = 0;
    /** Of the first window, by group. */
    std::map<uint64_t, double> ratios;
    /** Something of ours goes to the grid plugin. */
    bool ours = false;
    wf::wl_idle_call idle, raise;
    /** The window under the last press: the one that is resized. */
    uint32_t pressed = 0;
    /** Keys and dragging to an edge mean something else meanwhile. */
    std::map<std::string, std::string> replaced;

    static tile_t *data(wayfire_toplevel_view view)
    {
        return view->get_data_safe<tile_t>().get();
    }

    static bool tiled(wayfire_toplevel_view view)
    {
        return view && view->has_data<tile_t>() && data(view)->place;
    }

    static bool wants(wayfire_toplevel_view view)
    {
        auto min = view->toplevel()->get_min_size(), max = view->toplevel()->get_max_size();
        const bool one_size = (min.width > 0) && (min.height > 0) && (min == max);
        return (view->role == wf::VIEW_ROLE_TOPLEVEL) && view->is_mapped() && view->get_output() &&
               !view->parent && !view->sticky && !one_size && !view->has_data("wm-actions-above") &&
               !data(view)->floating;
    }

    // ---- places -----------------------------------------------------------

    static wf::pointf_t offset(wf::output_t *output, wf::point_t ws)
    {
        auto size = output->get_screen_size();
        auto here = output->wset()->get_current_workspace();
        return {(ws.x - here.x) * size.width, (ws.y - here.y) * size.height};
    }

    rect_t room(wf::output_t *output)
    {
        auto a = output->workarea->get_workarea();
        const int g = std::max(0, int(gap));
        // whole pixels inside it (with a fractional scale it may not be)
        const int x = std::ceil(a.x) + g, y = std::ceil(a.y) + g;
        return {x, y, std::max(1, int(std::floor(a.x + a.width)) - g - x),
            std::max(1, int(std::floor(a.y + a.height)) - g - y)};
    }

    static rect_t rect(const wf::geometry_t& g)
    {
        return {int(std::lround(g.x)), int(std::lround(g.y)), int(std::lround(g.width)), int(std::lround(g.height))};
    }

    static wf::geometry_t geometry(const rect_t& r)
    {
        return {double(r.x), double(r.y), double(r.width), double(r.height)};
    }

    /** Where it is or goes, on its workspace. */
    static wf::geometry_t own_place(wayfire_toplevel_view view)
    {
        auto at = view->get_pending_geometry();
        if (view->pending_tiled_edges() || view->pending_fullscreen())
        {
            at = wf::get_core().default_wm->get_last_windowed_geometry(view).value_or(at);
        }

        auto size = view->get_output()->get_screen_size();
        auto wrap = [] (double v, double n) { return v - std::floor(v / n) * n; };
        at.x = wrap(at.x + at.width / 2, size.width) - at.width / 2;
        at.y = wrap(at.y + at.height / 2, size.height) - at.height / 2;
        return at;
    }

    /** With grid's animation when it can be seen. */
    void put(wayfire_toplevel_view view, wf::geometry_t to, uint32_t edges, bool still)
    {
        auto output = view->get_output();
        auto ws     = data(view)->ws;
        auto there  = to + offset(output, ws);
        if ((view->get_pending_geometry() == there) && (view->pending_tiled_edges() == edges))
        {
            return;
        }

        if (still || (ws != output->wset()->get_current_workspace()))
        {
            view->toplevel()->pending().tiled_edges = edges;
            view->set_geometry(there);
            return;
        }

        wf::view_tile_request_signal ev;
        ev.view  = view;
        ev.edges = edges;
        ev.workspace    = ws;
        ev.desired_size = to;
        ours = true;
        output->emit(&ev);
        ours = false;
        if (!ev.carried_out)
        {
            view->toplevel()->pending().tiled_edges = edges;
            view->set_geometry(there);
        }
    }

    /** Not tiled any more; back to where it was, or it stays. */
    void let_go(wayfire_toplevel_view view, bool back)
    {
        auto d = data(view);
        if (!d->place)
        {
            return;
        }

        d->place.reset();
        d->filled = false;
        d->group  = 0;
        d->weight = 1;
        if (back && view->is_mapped() && view->get_output() && !view->pending_fullscreen())
        {
            auto area = view->get_output()->workarea->get_workarea();
            auto to   = d->before.value_or(wf::geometry_t{area.x + area.width / 6, area.y + area.height / 6,
                area.width * 2 / 3, area.height * 2 / 3});
            put(view, to, 0, false);
            wf::get_core().default_wm->update_last_windowed_geometry(view, to);
        }

        d->before.reset();
    }

    // ---- who belongs together -----------------------------------------------

    using group_t = std::vector<wayfire_toplevel_view>;

    static void sort(group_t& windows)
    {
        std::sort(windows.begin(), windows.end(), [] (auto a, auto b) { return data(a)->order < data(b)->order; });
    }

    /** The tiled ones of a workspace, in their order. */
    static group_t on_workspace(wf::output_t *output, wf::point_t ws)
    {
        group_t out;
        for (auto& v : output->wset()->get_views(wf::WSET_MAPPED_ONLY))
        {
            if (tiled(v) && (data(v)->ws == ws))
            {
                out.push_back(v);
            }
        }

        sort(out);
        return out;
    }

    static std::vector<rect_t> places(const group_t& windows)
    {
        std::vector<rect_t> out;
        for (auto& v : windows)
        {
            out.push_back(*data(v)->place);
        }

        return out;
    }

    static std::vector<tiling::window_t> sizes(const group_t& windows)
    {
        std::vector<tiling::window_t> out;
        for (auto& v : windows)
        {
            auto min = v->toplevel()->get_min_size();
            out.push_back({min.width, min.height, data(v)->weight});
        }

        return out;
    }

    double& ratio(uint64_t group)
    {
        return ratios.emplace(group, tiling::RATIO).first->second;
    }

    /* Workspaces come and go before this one, and windows move between them:
     * the windows that were already here together stay as they are, the
     * others come after them. */
    uint64_t settle(group_t& windows, wf::point_t ws, std::set<uint64_t>& taken)
    {
        std::map<uint64_t, std::pair<bool, int>> known;
        for (auto& v : windows)
        {
            auto d = data(v);
            if (d->group && !taken.count(d->group))
            {
                auto& k  = known[d->group];
                k.first |= d->ws == ws;
                k.second++;
            }
        }

        uint64_t group = 0;
        std::pair<bool, int> best = {false, 0};
        for (auto& [id, k] : known)
        {
            if (k > best)
            {
                group = id;
                best  = k;
            }
        }

        group = group ? group : ++counter;
        taken.insert(group);
        sort(windows);
        for (auto& v : windows)
        {
            auto d = data(v);
            if (d->group != group)
            {
                d->group  = group;
                d->order  = ++counter;
                d->weight = 1;
            }

            d->ws = ws;
        }

        sort(windows);
        return group;
    }

    // ---- all of it ----------------------------------------------------------

    wayfire_toplevel_view resizing(wf::output_t *output)
    {
        if (!output->is_plugin_active("resize"))
        {
            return nullptr;
        }

        for (auto& v : output->wset()->get_views(wf::WSET_MAPPED_ONLY))
        {
            if ((v->get_id() == pressed) && tiled(v))
            {
                return v;
            }
        }

        return nullptr;
    }

    void arrange(wf::output_t *output, std::set<uint64_t>& taken)
    {
        auto wset = output->wset();
        auto held = resizing(output);
        std::map<int, group_t> all;
        for (auto& v : wset->get_views(wf::WSET_MAPPED_ONLY))
        {
            if (!wants(v))
            {
                let_go(v, true);
            } else if (!v->minimized)
            {
                auto d = data(v);
                if (!d->before)
                {
                    d->before = own_place(v);
                }

                const bool here = d->place && ((v == held) || (v == drag->view) || v->pending_fullscreen());
                all[here ? d->ws.x : wset->get_view_main_workspace(v).x].push_back(v);
            }
        }

        const auto area = room(output);
        const auto grid = wset->get_workspace_grid_size();
        for (auto& [x, windows] : all)
        {
            const wf::point_t ws = {std::clamp(x, 0, grid.width - 1), 0};
            const auto group     = settle(windows, ws, taken);
            // a new window is not hidden by one that fills the screen
            if (std::any_of(windows.begin(), windows.end(), [] (auto v) { return !data(v)->place; }))
            {
                std::for_each(windows.begin(), windows.end(), [] (auto v) { data(v)->filled = false; });
            }

            const auto to = tiling::layout(area, std::max(0, int(gap)), ratio(group), sizes(windows));
            for (size_t i = 0; i < windows.size(); i++)
            {
                auto v = windows[i];
                auto d = data(v);
                const bool fresh = !d->place;
                d->place = to[i];
                if ((v == held) || (v == drag->view) || v->pending_fullscreen())
                {
                    continue;
                }

                auto work = output->workarea->get_workarea();
                put(v, d->filled ? work : geometry(to[i]), d->filled ? wf::TILED_EDGES_ALL : 0, fresh || held);
            }
        }
    }

    void arrange()
    {
        if (!on)
        {
            return;
        }

        std::set<uint64_t> taken;
        for (auto& output : wf::get_core().output_layout->get_outputs())
        {
            arrange(output, taken);
        }

        for (auto it = ratios.begin(); it != ratios.end();)
        {
            it = taken.count(it->first) ? std::next(it) : ratios.erase(it);
        }
    }

    void soon()
    {
        if (on)
        {
            idle.run_once([=] { arrange(); });
        }
    }

    // ---- what happens --------------------------------------------------------

    template<class Signal>
    using listener_t = wf::signal::connection_t<Signal>;

    listener_t<wf::view_mapped_signal> on_mapped = [=] (auto) { soon(); };
    listener_t<wf::view_unmapped_signal> on_unmapped = [=] (auto) { soon(); };
    listener_t<wf::view_moved_to_wset_signal> on_moved = [=] (auto) { soon(); };
    listener_t<wf::view_minimized_signal> on_minimized = [=] (auto) { soon(); };
    listener_t<wf::view_set_sticky_signal> on_sticky   = [=] (auto) { soon(); };
    listener_t<wf::view_change_workspace_signal> on_other_workspace = [=] (auto) { soon(); };
    listener_t<wf::workarea_changed_signal> on_workarea = [=] (auto) { soon(); };
    listener_t<wf::view_parent_changed_signal> on_parent = [=] (auto) { soon(); };
    listener_t<wf::wm_actions_above_changed_signal> on_above = [=] (auto) { soon(); };
    listener_t<wf::view_fullscreen_signal> on_fullscreen     = [=] (auto) { soon(); };

    /* Its edge is dragged, or it went to another workspace. */
    listener_t<wf::view_geometry_changed_signal> on_geometry = [=] (wf::view_geometry_changed_signal *ev)
    {
        if (!on || !tiled(ev->view) || !ev->view->get_output())
        {
            return;
        }

        auto output = ev->view->get_output();
        if (ev->view == resizing(output))
        {
            auto windows = on_workspace(output, data(ev->view)->ws);
            auto all     = sizes(windows);
            const size_t i = std::find(windows.begin(), windows.end(), ev->view) - windows.begin();
            auto g = ev->view->get_pending_geometry();
            tiling::resized(room(output), std::max(0, int(gap)), ratio(data(ev->view)->group), all, i,
                rect(g));
            data(ev->view)->weight = all[i].weight;
        }

        soon();
    };

    listener_t<wf::view_tile_request_signal> on_tile = [=] (wf::view_tile_request_signal *ev)
    {
        if (!on || ours || ev->carried_out || !tiled(ev->view))
        {
            return;
        }

        // it was set already
        auto d = data(ev->view);
        ev->view->toplevel()->pending().tiled_edges = d->filled ? wf::TILED_EDGES_ALL : 0;
        ev->carried_out = true;
        fill(ev->view, (ev->edges == wf::TILED_EDGES_ALL) && !d->filled);
    };

    void fill(wayfire_toplevel_view view, bool filled)
    {
        for (auto& v : on_workspace(view->get_output(), data(view)->ws))
        {
            data(v)->filled = filled && (v == view);
        }

        soon();
    }

    // back from the full screen to its place
    listener_t<wf::view_fullscreen_request_signal> on_fullscreen_request = [=] (wf::view_fullscreen_request_signal *ev)
    {
        if (on && !ev->carried_out && !ev->state && tiled(ev->view) && !data(ev->view)->filled)
        {
            ev->desired_size = geometry(*data(ev->view)->place);
        }

        soon();
    };

    listener_t<wf::keyboard_focus_changed_signal> on_focus = [=] (wf::keyboard_focus_changed_signal *ev)
    {
        auto view = wf::toplevel_cast(wf::node_to_view(ev->new_focus));
        view = view ? wf::find_topmost_parent(view) : view;
        if (!on || !tiled(view) || !view->get_output())
        {
            return;
        }

        auto windows = on_workspace(view->get_output(), data(view)->ws);
        if (!data(view)->filled &&
            std::any_of(windows.begin(), windows.end(), [] (auto v) { return data(v)->filled; }))
        {
            fill(view, false);
        }

        raise.run_once([=] { raise_floating(); });
    };

    /** The windows that are not tiled stay above the others. */
    void raise_floating()
    {
        auto view = wf::toplevel_cast(wf::get_core().seat->get_active_view());
        view = view ? wf::find_topmost_parent(view) : view;
        if (!on || !tiled(view) || !view->get_output() || view->pending_fullscreen())
        {
            return;
        }

        auto wset = view->get_output()->wset();
        auto all  = wset->get_views(wf::WSET_MAPPED_ONLY | wf::WSET_EXCLUDE_MINIMIZED | wf::WSET_CURRENT_WORKSPACE |
            wf::WSET_SORT_STACKING);
        // the topmost is the first: from below, so they keep their order
        for (auto it = all.rbegin(); it != all.rend(); ++it)
        {
            if (!tiled(*it) && !(*it)->parent && ((*it)->role == wf::VIEW_ROLE_TOPLEVEL))
            {
                wf::view_bring_to_front(*it);
            }
        }
    }

    // ---- by hand ----------------------------------------------------------------

    void swap(wayfire_toplevel_view a, wayfire_toplevel_view b)
    {
        std::swap(data(a)->order, data(b)->order);
        std::swap(data(a)->weight, data(b)->weight);
        soon();
    }

    /** As it was when a window was picked up. */
    struct slot_t
    {
        wayfire_toplevel_view view;
        rect_t place;
        uint64_t order;
        double weight;
    };
    std::vector<slot_t> picked;

    /* A window dragged over another one takes its place at once. Only these
     * two change places, not those it came past. */
    listener_t<wf::move_drag::drag_motion_signal> on_drag = [=] (wf::move_drag::drag_motion_signal *ev)
    {
        auto view   = drag->view;
        auto output = drag->current_output;
        if (!on || !tiled(view) || !output || (view->get_output() != output) || !output->is_plugin_active("move") ||
            drag->is_view_held_in_place())
        {
            return;
        }

        auto windows = on_workspace(output, data(view)->ws);
        if (picked.empty())
        {
            for (auto& v : windows)
            {
                picked.push_back({v, *data(v)->place, data(v)->order, data(v)->weight});
            }
        }

        const auto o = output->get_layout_geometry();
        slot_t *from = nullptr, *to = nullptr;
        for (auto& s : picked)
        {
            from = s.view == view ? &s : from;
            to   = s.place.has(ev->current_position.x - o.x, ev->current_position.y - o.y) ? &s : to;
        }

        // one came or went meanwhile: from now on as it is now
        if (!from || (windows.size() != picked.size()) ||
            !std::all_of(picked.begin(), picked.end(), [&] (auto& s)
            {
                return std::find(windows.begin(), windows.end(), s.view) != windows.end();
            }))
        {
            picked.clear();
            return;
        }

        if (!to || (data(view)->order == to->order))
        {
            return;
        }

        for (auto& s : picked)
        {
            auto& as = &s == from ? *to : &s == to ? *from : s;
            data(s.view)->order  = as.order;
            data(s.view)->weight = as.weight;
        }

        arrange();
    };

    listener_t<wf::move_drag::drag_done_signal> on_dropped = [=] (auto)
    {
        picked.clear();
        soon();
    };

    listener_t<wf::input_event_signal<wlr_pointer_button_event>> on_button =
        [=] (wf::input_event_signal<wlr_pointer_button_event> *ev)
    {
        if (ev->event->state == WL_POINTER_BUTTON_STATE_PRESSED)
        {
            press(wf::get_core().get_cursor_position());
        } else
        {
            soon();
        }
    };

    listener_t<wf::post_input_event_signal<wlr_touch_down_event>> on_touch =
        [=] (wf::post_input_event_signal<wlr_touch_down_event> *ev)
    {
        press(wf::get_core().get_touch_position(ev->event->touch_id));
    };

    void press(wf::pointf_t at)
    {
        auto view = wf::get_core().get_view_at(at);
        pressed = view ? view->get_id() : 0;
    }

    void let_float(wayfire_toplevel_view view, bool back)
    {
        let_go(view, back);
        data(view)->floating = true;
        soon();
    }

    void toggle(wayfire_toplevel_view view)
    {
        if (tiled(view))
        {
            let_float(view, true);
        } else
        {
            data(view)->floating = false;
            soon();
        }

        raise.run_once([=] { raise_floating(); });
    }

    listener_t<tiling_signal> on_asked = [=] (tiling_signal *ev)
    {
        if (on && (ev->what == tiling_signal::TOGGLE))
        {
            toggle(ev->view);
        } else if (on && (ev->what == tiling_signal::FLOAT))
        {
            let_float(ev->view, false);
        }

        ev->on    = on;
        ev->tiled = on && tiled(ev->view);
    };

    /** The window in use, while nothing else has the screen. */
    wayfire_toplevel_view active()
    {
        auto view = wf::toplevel_cast(wf::get_core().seat->get_active_view());
        view = view ? wf::find_topmost_parent(view) : view;
        const bool ready = view && view->get_output() && (view->role == wf::VIEW_ROLE_TOPLEVEL) &&
            view->get_output()->can_activate_plugin(&grab_interface);
        return ready ? view : nullptr;
    }

    bool go(int dx, int dy, bool along)
    {
        auto view = active();
        if (!view || (along && !tiled(view)))
        {
            return false;
        }

        auto windows = on_workspace(view->get_output(), view->get_output()->wset()->get_current_workspace());
        auto g = view->get_pending_geometry();
        const rect_t from = tiled(view) ? *data(view)->place : rect(g);
        const int i = tiling::beside(from, places(windows), dx, dy);
        if (i < 0)
        {
            return true;
        }

        if (along)
        {
            swap(view, windows[i]);
        } else
        {
            wf::get_core().default_wm->focus_raise_view(windows[i]);
        }

        return true;
    }

    struct key_t
    {
        wf::option_wrapper_t<wf::keybinding_t> option;
        wf::key_callback does;
    };
    std::vector<std::unique_ptr<key_t>> keys;

    void add_key(std::string name, std::function<bool()> does)
    {
        auto key = std::make_unique<key_t>();
        key->option.load_option("splash-tiling/" + name);
        key->does = [does] (auto) { return does(); };
        keys.push_back(std::move(key));
    }

    // ---- on and off -----------------------------------------------------------

    void replace(const std::string& name, const std::string& value)
    {
        if (auto option = wf::get_core().config->get_option(name))
        {
            replaced[name] = option->get_value_str();
            option->set_value_str(value);
        }
    }

    std::vector<wayfire_toplevel_view> all_windows()
    {
        std::vector<wayfire_toplevel_view> out;
        for (auto& v : wf::get_core().get_all_views())
        {
            auto t = wf::toplevel_cast(v);
            if (t && (t->role == wf::VIEW_ROLE_TOPLEVEL))
            {
                out.push_back(t);
            }
        }

        return out;
    }

    void start()
    {
        on = true;
        for (auto name : {"grid/slot_l", "grid/slot_r", "grid/restore", "wm-actions/toggle_maximize"})
        {
            replace(name, "none");
        }

        replace("move/enable_snap", "false");
        for (auto& key : keys)
        {
            wf::get_core().bindings->add_key(key->option, &key->does);
        }

        // from left to right, as they are now
        auto all = all_windows();
        std::stable_sort(all.begin(), all.end(), [] (auto a, auto b)
        {
            return a->get_pending_geometry().x < b->get_pending_geometry().x;
        });
        for (auto& v : all)
        {
            auto d = data(v);
            *d = tile_t{};
            d->order = ++counter;
        }

        soon();
    }

    void stop()
    {
        for (auto& key : keys)
        {
            wf::get_core().bindings->rem_binding(&key->does);
        }

        for (auto& [name, value] : replaced)
        {
            wf::get_core().config->get_option(name)->set_value_str(value);
        }

        replaced.clear();
        on = false;
        idle.disconnect();
        raise.disconnect();
        for (auto& v : all_windows())
        {
            let_go(v, true);
        }

        ratios.clear();
    }

    std::function<void()> on_enabled = [=]
    {
        if (enabled != on)
        {
            enabled ? start() : stop();
        }
    };

  public:
    void init() override
    {
        init_output_tracking();
        auto& core = wf::get_core();
        core.connect(&on_mapped);
        core.connect(&on_unmapped);
        core.connect(&on_moved);
        core.connect(&on_focus);
        core.connect(&on_button);
        core.connect(&on_touch);
        core.connect(&on_asked);
        drag->connect(&on_drag);
        drag->connect(&on_dropped);
        for (auto [name, x, y] : {std::tuple{"left", -1, 0}, {"right", 1, 0}, {"up", 0, -1}, {"down", 0, 1}})
        {
            add_key(std::string("focus_") + name, [=, x = x, y = y] { return go(x, y, false); });
            add_key(std::string("move_") + name, [=, x = x, y = y] { return go(x, y, true); });
        }

        add_key("toggle", [=]
        {
            auto view = active();
            return view && (toggle(view), true);
        });
        enabled.set_callback(on_enabled);
        gap.set_callback([=] { soon(); });
        on_enabled();
    }

    void handle_new_output(wf::output_t *output) override
    {
        output->connect(&on_tile);
        output->connect(&on_fullscreen_request);
        output->connect(&on_fullscreen);
        output->connect(&on_minimized);
        output->connect(&on_sticky);
        output->connect(&on_other_workspace);
        output->connect(&on_workarea);
        output->connect(&on_parent);
        output->connect(&on_above);
        output->connect(&on_geometry);
        soon();
    }

    void handle_output_removed(wf::output_t*) override
    {
        soon();
    }

    void fini() override
    {
        if (on)
        {
            stop();
        }

        fini_output_tracking();
        for (auto& v : wf::get_core().get_all_views())
        {
            v->erase_data<tile_t>();
        }
    }
};
}

DECLARE_WAYFIRE_PLUGIN(splash::splash_tiling_t);
