/*
 * splash-windows: a menu on the maximize button of every app.
 *
 * An app draws its own buttons and only asks the compositor to be maximized.
 * When that comes from a click on the app's window, splash-shell is asked to
 * open its menu instead. All else maximizes as always: a double click on the
 * title bar, Super+Up, a window dragged to the top edge, and everything while
 * no shell listens, so the button never does nothing.
 *
 * IPC:
 *   splash-windows/watch            this connection gets {"event":
 *                                   "splash-windows-menu", ...} from now on
 *   splash-windows/do {id, action}  "slot" (with "slot": 0-9, as the grid
 *                                   plugin: 5 fills, 0 restores), "center",
 *                                   "place" (with "x", "y", "width",
 *                                   "height" on the monitor), "fullscreen", "above", "sticky", "tile",
 *                                   "workspace" (with "by"), "output" (with
 *                                   "name")
 *   splash-windows/watch-right      this connection hears of each right click
 *                                   on a window from now on: {"event":
 *                                   "splash-windows-right", "id", "output",
 *                                   "x", "y"} (on the monitor), and then of
 *                                   the first thing done elsewhere:
 *                                   "splash-windows-elsewhere". For the logins
 *                                   that Passwords offers at a field; a click
 *                                   on those is not elsewhere.
 *                                   (that is "splash-windows-chosen")
 *   splash-windows/ctrl             {"ctrl": whether that key is held}; the
 *                                   desktop has no keyboard to know it from
 *
 * Super+C, Super+X and Super+V copy, cut and paste as on a Mac (options copy,
 * cut and paste): the app in use gets the keys it knows for that, Ctrl+C and
 * so on, and a terminal, where those mean something else, Ctrl+Shift+C.
 *
 * With Ctrl, held before or pressed during it, a drag between apps copies: an
 * app does not hear of the keyboard while it drags, and only knows of keys
 * before that when it had the focus.
 */
#include <wayfire/bindings-repository.hpp>
#include <wayfire/core.hpp>
#include <wayfire/output.hpp>
#include <wayfire/seat.hpp>
#include <wayfire/output-layout.hpp>
#include <wayfire/plugin.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/toplevel-view.hpp>
#include <wayfire/util.hpp>
#include <wayfire/view-helpers.hpp>
#include <wayfire/window-manager.hpp>
#include <wayfire/workarea.hpp>
#include <wayfire/workspace-set.hpp>
#include <wayfire/plugins/grid.hpp>
#include <wayfire/plugins/wm-actions-signals.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>

#include "splash-decoration.hpp"
#include "splash-tiling.hpp"

#include <algorithm>
#include <cctype>
#include <cmath>
#include <functional>
#include <string>
#include <vector>
#include <linux/input-event-codes.h>
#include <xkbcommon/xkbcommon.h>
#include <wayfire/nonstd/wlroots-full.hpp>

// wlr_xdg_shell.h needs headers that wayland-scanner makes; these two do not
extern "C"
{
struct wlr_xdg_surface;
struct wlr_xdg_surface *wlr_xdg_surface_try_from_wlr_surface(struct wlr_surface *surface);
uint32_t wlr_xdg_surface_schedule_configure(struct wlr_xdg_surface *surface);
}

namespace splash
{
/** An app answers a click in this time, or it was not the click. */
static constexpr int64_t ANSWER_MS = 500;
/** GTK's gtk-double-click-time and -distance, with some room. */
static constexpr int64_t DOUBLE_MS = 500;
static constexpr double NEAR = 8;

/** Wayfire's own window manager, which asks first. */
class window_manager_t : public wf::window_manager_t
{
  public:
    /** Whether the menu opens instead. */
    std::function<bool(wayfire_toplevel_view)> asks;

    void tile_request(wayfire_toplevel_view view, uint32_t edges, std::optional<wf::point_t> ws) override
    {
        const bool button = !ws && ((edges == 0) || (edges == wf::TILED_EDGES_ALL));
        if (!button || !asks(view))
        {
            wf::window_manager_t::tile_request(view, edges, ws);
        }
    }
};

class splash_windows_t : public wf::plugin_interface_t
{
    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;
    std::vector<wf::ipc::client_interface_t*> watchers, right_watchers;
    /** There was a right click, and nothing after it yet. */
    bool right = false;

    void right_click(wf::pointf_t at)
    {
        auto view   = wf::toplevel_cast(wf::get_core().get_view_at(at));
        auto output = view ? view->get_output() : nullptr;
        if (!output)
        {
            return;
        }

        const auto layout = output->get_layout_geometry();
        wf::json_t event;
        event["event"]  = "splash-windows-right";
        event["id"]     = view->get_id();
        event["output"] = output->to_string();
        event["x"] = int(at.x - layout.x);
        event["y"] = int(at.y - layout.y);
        for (auto client : right_watchers)
        {
            right |= client->send_json(event);
        }
    }

    void elsewhere()
    {
        if (!right)
        {
            return;
        }

        right = false;
        wf::json_t event;
        event["event"] = "splash-windows-elsewhere";
        for (auto client : right_watchers)
        {
            client->send_json(event);
        }
    }

    void pressed_at(wf::pointf_t at)
    {
        auto view = right ? wf::get_core().get_view_at(at) : nullptr;
        if (!view || (view->get_app_id() != "splash-passwords"))
        {
            elsewhere();
            return;
        }

        // with a menu of the app open too, this press only closes that one
        wf::json_t event;
        event["event"] = "splash-windows-chosen";
        for (auto client : right_watchers)
        {
            client->send_json(event);
        }
    }

    /** The last press, and whether it became a click. */
    struct
    {
        uint32_t view = 0;
        wf::pointf_t at = {0, 0};
        int64_t pressed = 0, released = 0;
        bool twice = false, clicked = false;
    } last;

    void press(wayfire_view view, wf::pointf_t at)
    {
        const auto now = wf::get_current_time();
        const uint32_t id = view ? view->get_id() : 0;
        last.twice   = (id == last.view) && (now - last.pressed < DOUBLE_MS) && near(at);
        last.view    = id;
        last.at      = at;
        last.pressed = now;
        last.clicked = false;
    }

    void release(wf::pointf_t at)
    {
        last.released = wf::get_current_time();
        // moved: a window dragged to the edge, or a changed mind
        last.clicked = last.view && !last.twice && near(at);
    }

    bool near(wf::pointf_t at) const
    {
        return std::hypot(at.x - last.at.x, at.y - last.at.y) <= NEAR;
    }

    wf::signal::connection_t<wf::input_event_signal<wlr_pointer_button_event>> on_button =
        [=] (wf::input_event_signal<wlr_pointer_button_event> *ev)
    {
        const auto at = wf::get_core().get_cursor_position();
        if (!right_watchers.empty() && (ev->event->state == WL_POINTER_BUTTON_STATE_PRESSED))
        {
            pressed_at(at);
            if (ev->event->button == BTN_RIGHT)
            {
                right_click(at);
            }
        }

        if (ev->event->button != BTN_LEFT)
        {
            last.clicked = false;
        } else if (ev->event->state == WL_POINTER_BUTTON_STATE_PRESSED)
        {
            press(wf::get_core().get_view_at(at), at);
        } else
        {
            release(at);
        }
    };

    wf::signal::connection_t<wf::post_input_event_signal<wlr_touch_down_event>> on_touch =
        [=] (wf::post_input_event_signal<wlr_touch_down_event> *ev)
    {
        const auto at = wf::get_core().get_touch_position(ev->event->touch_id);
        pressed_at(at);
        press(wf::get_core().get_view_at(at), at);
    };

    wf::signal::connection_t<wf::input_event_signal<wlr_touch_up_event>> on_touch_up =
        [=] (wf::input_event_signal<wlr_touch_up_event> *ev)
    {
        release(wf::get_core().get_touch_position(ev->event->touch_id));
    };

    // a shortcut is not the click before it
    wf::signal::connection_t<wf::input_event_signal<wlr_keyboard_key_event>> on_key =
        [=] (wf::input_event_signal<wlr_keyboard_key_event>*)
    {
        last.clicked = false;
        elsewhere();
    };

    static bool ctrl()
    {
        return wf::get_core().seat->get_keyboard_modifiers() & WLR_MODIFIER_CTRL;
    }

    /* What wlroots picks when both sides of the drag can. */
    static void choose_drag_action()
    {
        auto seat   = wf::get_core().get_current_seat();
        auto source = seat->drag ? seat->drag->source : nullptr;
        const uint32_t action = ctrl() ? WL_DATA_DEVICE_MANAGER_DND_ACTION_COPY : WL_DATA_DEVICE_MANAGER_DND_ACTION_NONE;
        if (!source)
        {
            return;
        }

        source->compositor_action = action;
        // it only picks again when the app below the pointer answers, which
        // need not happen before the drop
        wlr_data_offer *offer;
        wl_list_for_each(offer, &seat->drag_offers, link)
        {
            const uint32_t can = offer->actions & std::max(source->actions, 0);
            if ((offer->source != source) || !can || offer->in_ask)
            {
                continue;
            }

            const uint32_t wanted = (action & can) ? action : (offer->preferred_action & can);
            // as wlroots: without a wish the first there is
            const auto now = wl_data_device_manager_dnd_action(wanted ? wanted : (can & -can));
            if (now != source->current_dnd_action)
            {
                wlr_data_source_dnd_action(source, now);
                if (wl_resource_get_version(offer->resource) >= WL_DATA_OFFER_ACTION_SINCE_VERSION)
                {
                    wl_data_offer_send_action(offer->resource, now);
                }
            }
        }
    }

    wf::signal::connection_t<wf::input_event_signal<wlr_pointer_motion_event>> on_motion =
        [=] (wf::input_event_signal<wlr_pointer_motion_event>*) { choose_drag_action(); };
    wf::signal::connection_t<wf::input_event_signal<wlr_pointer_motion_absolute_event>> on_motion_absolute =
        [=] (wf::input_event_signal<wlr_pointer_motion_absolute_event>*) { choose_drag_action(); };

    wf::option_wrapper_t<wf::keybinding_t> copy_key{"splash-windows/copy"};
    wf::option_wrapper_t<wf::keybinding_t> cut_key{"splash-windows/cut"};
    wf::option_wrapper_t<wf::keybinding_t> paste_key{"splash-windows/paste"};

    static bool is_terminal(wlr_surface *surface)
    {
        auto view = wf::wl_surface_to_wayfire_view(surface->resource);
        auto id   = view ? view->get_app_id() : "";
        std::transform(id.begin(), id.end(), id.begin(), [] (unsigned char c) { return std::tolower(c); });
        // Terminal, xterm, WezTerm, Terminator, ...
        for (auto name : {"term", "konsole", "org.gnome.console", "kitty", "alacritty", "foot", "ghostty", "ptyxis",
            "tilix", "yakuake", "guake", "blackbox"})
        {
            if (id.find(name) != std::string::npos)
            {
                return true;
            }
        }

        return false;
    }

    /* The key that types this letter now, or else (Greek, Cyrillic) the one
     * that does on most keyboards, which apps go by then. */
    static uint32_t key_for(wlr_keyboard *keyboard, xkb_keysym_t letter, uint32_t usual)
    {
        const auto layout = xkb_state_serialize_layout(keyboard->xkb_state, XKB_STATE_LAYOUT_EFFECTIVE);
        const auto last   = xkb_keymap_max_keycode(keyboard->keymap);
        for (auto code = std::max<xkb_keycode_t>(xkb_keymap_min_keycode(keyboard->keymap), 8); code <= last; code++)
        {
            const xkb_keysym_t *syms;
            if ((xkb_keymap_key_get_syms_by_level(keyboard->keymap, code, layout, 0, &syms) == 1) && (syms[0] == letter))
            {
                return code - 8;
            }
        }

        return usual;
    }

    /* Types Ctrl and this letter in what has the keyboard. */
    static bool type(xkb_keysym_t letter, uint32_t usual)
    {
        auto seat     = wf::get_core().get_current_seat();
        auto keyboard = wlr_seat_get_keyboard(seat);
        auto surface  = seat->keyboard_state.focused_surface;
        if (!surface || !keyboard || !keyboard->keymap || !keyboard->xkb_state)
        {
            return false;
        }

        const bool terminal = is_terminal(surface);
        if (terminal && (letter == XKB_KEY_x))
        {
            // nothing can be cut out of one, and programs get Ctrl+X
            return true;
        }

        std::vector<uint32_t> keys{KEY_LEFTCTRL};
        if (terminal)
        {
            keys.push_back(KEY_LEFTSHIFT);
        }

        keys.push_back(key_for(keyboard, letter, usual));

        // Super is still held: not for the app, as long as this takes
        std::vector<uint32_t> held;
        for (auto key : wf::get_core().seat->get_pressed_keys())
        {
            if ((key == KEY_LEFTMETA) || (key == KEY_RIGHTMETA))
            {
                held.push_back(key);
            }
        }

        const uint32_t now = wf::get_current_time();
        auto send = [&] (uint32_t key, bool down)
        {
            wlr_seat_keyboard_notify_key(seat, now, key, down ? WL_KEYBOARD_KEY_STATE_PRESSED : WL_KEYBOARD_KEY_STATE_RELEASED);
        };

        auto with = keyboard->modifiers;
        with.latched   = 0;
        with.depressed = WLR_MODIFIER_CTRL | (terminal ? WLR_MODIFIER_SHIFT : 0);
        for (auto key : held)
        {
            send(key, false);
        }

        // Wayland apps go by the modifiers, those of X11 by the keys
        wlr_seat_keyboard_notify_modifiers(seat, &with);
        for (auto key : keys)
        {
            send(key, true);
        }

        for (auto key = keys.rbegin(); key != keys.rend(); ++key)
        {
            send(*key, false);
        }

        for (auto key : held)
        {
            send(key, true);
        }

        wlr_seat_keyboard_notify_modifiers(seat, &keyboard->modifiers);
        return true;
    }

    wf::key_callback on_copy  = [=] (const wf::keybinding_t&) { return type(XKB_KEY_c, KEY_C); };
    wf::key_callback on_cut   = [=] (const wf::keybinding_t&) { return type(XKB_KEY_x, KEY_X); };
    wf::key_callback on_paste = [=] (const wf::keybinding_t&) { return type(XKB_KEY_v, KEY_V); };

    wf::wl_idle_call key_counted;
    wf::signal::connection_t<wf::post_input_event_signal<wlr_keyboard_key_event>> on_key_done =
        [=] (wf::post_input_event_signal<wlr_keyboard_key_event>*)
    {
        // wlroots only counts the key after this
        key_counted.run_once([] { choose_drag_action(); });
    };

    wf::ipc::method_callback ipc_ctrl = [=] (const wf::json_t&) -> wf::json_t
    {
        auto answer = wf::ipc::json_ok();
        answer["ctrl"] = ctrl();
        return answer;
    };

    wf::signal::connection_t<wf::ipc::client_disconnected_signal> on_gone =
        [=] (wf::ipc::client_disconnected_signal *ev)
    {
        for (auto all : {&watchers, &right_watchers})
        {
            all->erase(std::remove(all->begin(), all->end(), ev->client), all->end());
        }
    };

    bool open_menu(wayfire_toplevel_view view)
    {
        auto output = view ? view->get_output() : nullptr;
        if (watchers.empty() || !output || !view->is_mapped() || view->pending_fullscreen() ||
            !last.clicked || (last.view != view->get_id()) ||
            (wf::get_current_time() - last.released > ANSWER_MS))
        {
            return false;
        }

        // one click, one menu
        last.clicked = false;
        return tell_menu(view, last.at);
    }

    wf::signal::connection_t<window_menu_signal> on_title_bar = [=] (window_menu_signal *ev)
    {
        if (ev->view->get_output() && ev->view->is_mapped() && !ev->view->pending_fullscreen())
        {
            tell_menu(ev->view, ev->at);
        }
    };

    bool tell_menu(wayfire_toplevel_view view, wf::pointf_t at)
    {
        auto output = view->get_output();
        const auto layout = output->get_layout_geometry();
        const auto window = view->get_geometry();
        auto wset = output->wset();

        wf::json_t event;
        event["event"]  = "splash-windows-menu";
        event["id"]     = view->get_id();
        event["output"] = output->to_string();
        event["x"] = int(at.x) - layout.x;
        event["y"] = int(at.y) - layout.y;
        event["width"]  = window.width;
        event["height"] = window.height;
        event["area"]   = wf::ipc::geometry_to_json(output->workarea->get_workarea());
        event["slot"]   = int(wf::grid::get_slot_from_tiled_edges(view->pending_tiled_edges()));
        event["above"]  = view->has_data("wm-actions-above");
        event["sticky"] = view->sticky;
        tiling_signal tiling;
        tiling.view = view;
        wf::get_core().emit(&tiling);
        event["tiling"] = tiling.on;
        event["tiled"]  = tiling.tiled;
        event["workspace"]  = wset->get_view_main_workspace(view).x;
        event["workspaces"] = wset->get_workspace_grid_size().width;
        event["outputs"]    = wf::json_t::array();
        for (auto& wo : wf::get_core().output_layout->get_outputs())
        {
            event["outputs"].append(wo->to_string());
        }

        bool told = false;
        for (auto client : watchers)
        {
            told |= client->send_json(event);
        }

        if (told)
        {
            // an app that asked is owed an answer, also when nothing changed
            if (auto surface = view->get_wlr_surface())
            {
                if (auto xdg = wlr_xdg_surface_try_from_wlr_surface(surface))
                {
                    wlr_xdg_surface_schedule_configure(xdg);
                }
            }
        }

        return told;
    }

    wf::ipc::method_callback_full ipc_watch =
        [=] (const wf::json_t&, wf::ipc::client_interface_t *client) -> wf::json_t
    {
        if (client && (std::find(watchers.begin(), watchers.end(), client) == watchers.end()))
        {
            watchers.push_back(client);
        }

        return wf::ipc::json_ok();
    };

    wf::ipc::method_callback_full ipc_watch_right =
        [=] (const wf::json_t&, wf::ipc::client_interface_t *client) -> wf::json_t
    {
        if (client && (std::find(right_watchers.begin(), right_watchers.end(), client) == right_watchers.end()))
        {
            right_watchers.push_back(client);
        }

        return wf::ipc::json_ok();
    };

    static void leave_fullscreen(wayfire_toplevel_view view)
    {
        if (view->pending_fullscreen())
        {
            wf::get_core().default_wm->fullscreen_request(view, nullptr, false);
        }
    }

    static void center(wayfire_toplevel_view view)
    {
        auto& wm   = *wf::get_core().default_wm;
        auto area  = view->get_output()->workarea->get_workarea();
        auto place = view->get_pending_geometry();
        leave_fullscreen(view);
        if (view->pending_tiled_edges())
        {
            // its own size again; one it never had: most of the screen
            place = wm.get_last_windowed_geometry(view).value_or(
                wf::geometry_t{0, 0, std::floor(area.width * 2 / 3), std::floor(area.height * 2 / 3)});
        }

        place.x = area.x + std::floor((area.width - place.width) / 2);
        // a window higher than the screen keeps its title bar
        place.y = area.y + std::max(0.0, std::floor((area.height - place.height) / 2));
        if (view->pending_tiled_edges())
        {
            wm.update_last_windowed_geometry(view, place);
            wm.tile_request(view, 0);
        } else
        {
            view->move(place.x, place.y);
        }
    }

    /* Here, as a window of its own size. One that cannot be so small stays on
     * the screen. */
    static void place(wayfire_toplevel_view view, wf::geometry_t to)
    {
        auto& wm  = *wf::get_core().default_wm;
        auto area = view->get_output()->workarea->get_workarea();
        auto min  = view->toplevel()->get_min_size();
        to.width  = std::clamp(to.width, std::min(std::max<double>(min.width, 1), area.width), area.width);
        to.height = std::clamp(to.height, std::min(std::max<double>(min.height, 1), area.height), area.height);
        to.x = std::clamp(to.x, area.x, area.x + area.width - to.width);
        to.y = std::clamp(to.y, area.y, area.y + area.height - to.height);
        leave_fullscreen(view);
        // "back to its own size", which is this one: with grid's animation
        wm.update_last_windowed_geometry(view, to);
        wm.tile_request(view, 0);
    }

    wf::ipc::method_callback ipc_do = [=] (const wf::json_t& data) -> wf::json_t
    {
        auto view   = wf::toplevel_cast(wf::ipc::find_view_by_id(wf::ipc::json_get_uint64(data, "id")));
        auto action = wf::ipc::json_get_string(data, "action");
        if (!view || !view->is_mapped() || !view->get_output())
        {
            return wf::ipc::json_error("no such window");
        }

        auto output = view->get_output();
        auto wset   = output->wset();
        auto& wm    = *wf::get_core().default_wm;
        // what this does is not the click on the button
        last.clicked = false;
        // a tiled window that gets a place by hand is let go; to fill the
        // screen and to come back from that it need not be
        const bool by_hand = (action == "center") || (action == "place") ||
            ((action == "slot") && (wf::ipc::json_get_uint64(data, "slot") % 5));
        if (by_hand || (action == "tile"))
        {
            tiling_signal tiling;
            tiling.view = view;
            tiling.what = by_hand ? tiling_signal::FLOAT : tiling_signal::TOGGLE;
            wf::get_core().emit(&tiling);
        }

        if (action == "tile")
        {
            return wf::ipc::json_ok();
        }

        if (action == "slot")
        {
            const auto slot = wf::ipc::json_get_uint64(data, "slot");
            if (slot > 9)
            {
                return wf::ipc::json_error("no such slot");
            }

            leave_fullscreen(view);
            wm.tile_request(view, wf::grid::get_tiled_edges_for_slot(slot));
        } else if (action == "center")
        {
            center(view);
        } else if (action == "place")
        {
            auto to = wf::ipc::geometry_from_json(data);
            if (!to)
            {
                return wf::ipc::json_error("no such place");
            }

            place(view, *to);
        } else if (action == "fullscreen")
        {
            wm.fullscreen_request(view, output, !view->pending_fullscreen());
        } else if (action == "above")
        {
            wf::wm_actions_set_above_state_signal ev;
            ev.view  = view;
            ev.above = !view->has_data("wm-actions-above");
            output->emit(&ev);
        } else if (action == "sticky")
        {
            view->set_sticky(!view->sticky);
        } else if (action == "workspace")
        {
            auto ws = wset->get_current_workspace();
            ws.x += wf::ipc::json_get_int64(data, "by") < 0 ? -1 : 1;
            if ((ws.x < 0) || (ws.x >= wset->get_workspace_grid_size().width))
            {
                return wf::ipc::json_error("no such workspace");
            }

            // along with it
            wset->request_workspace(ws, {view});
        } else if (action == "output")
        {
            const auto name = wf::ipc::json_get_string(data, "name");
            for (auto& wo : wf::get_core().output_layout->get_outputs())
            {
                if ((wo->to_string() == name) && (wo != output))
                {
                    wf::move_view_to_output(view, wo, true);
                    wm.focus_request(view);
                    return wf::ipc::json_ok();
                }
            }

            return wf::ipc::json_error("no such output");
        } else
        {
            return wf::ipc::json_error("no such action");
        }

        return wf::ipc::json_ok();
    };

  public:
    void init() override
    {
        auto wm = std::make_unique<window_manager_t>();
        wm->asks = [=] (wayfire_toplevel_view view) { return open_menu(view); };
        // it keeps nothing itself: what it knows of a window is with the window
        wf::get_core().default_wm = std::move(wm);
        wf::get_core().connect(&on_button);
        wf::get_core().connect(&on_touch);
        wf::get_core().connect(&on_touch_up);
        wf::get_core().connect(&on_key);
        wf::get_core().connect(&on_key_done);
        wf::get_core().bindings->add_key(copy_key, &on_copy);
        wf::get_core().bindings->add_key(cut_key, &on_cut);
        wf::get_core().bindings->add_key(paste_key, &on_paste);
        wf::get_core().connect(&on_motion);
        wf::get_core().connect(&on_title_bar);
        wf::get_core().connect(&on_motion_absolute);
        ipc_repo->connect(&on_gone);
        ipc_repo->register_method("splash-windows/watch", ipc_watch);
        ipc_repo->register_method("splash-windows/watch-right", ipc_watch_right);
        ipc_repo->register_method("splash-windows/do", ipc_do);
        ipc_repo->register_method("splash-windows/ctrl", ipc_ctrl);
    }

    void fini() override
    {
        for (auto callback : {&on_copy, &on_cut, &on_paste})
        {
            wf::get_core().bindings->rem_binding(callback);
        }

        ipc_repo->unregister_method("splash-windows/watch");
        ipc_repo->unregister_method("splash-windows/watch-right");
        ipc_repo->unregister_method("splash-windows/do");
        ipc_repo->unregister_method("splash-windows/ctrl");
        wf::get_core().default_wm = std::make_unique<wf::window_manager_t>();
    }
};
}

DECLARE_WAYFIRE_PLUGIN(splash::splash_windows_t);
