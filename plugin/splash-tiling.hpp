#pragma once
#include <wayfire/toplevel-view.hpp>

namespace splash
{
/** Emitted on the core by splash-windows, answered by splash-tiling. */
struct tiling_signal
{
    wayfire_toplevel_view view;
    enum { ASK, FLOAT, TOGGLE } what = ASK;
    /** The answer: whether windows are tiled, and whether this one is. */
    bool on = false, tiled = false;
};
}
