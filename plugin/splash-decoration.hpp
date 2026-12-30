#pragma once
#include <wayfire/toplevel-view.hpp>

namespace splash
{
/** Emitted on the core by splash-decoration, answered by splash-windows: the
 * menu of the maximize button, for a right click on a title bar. */
struct window_menu_signal
{
    wayfire_toplevel_view view;
    /** Where, over all monitors. */
    wf::pointf_t at;
};
}
