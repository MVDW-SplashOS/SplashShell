#!/usr/bin/env python3
"""A window with texts to select: app.py GTK-VERSION TITLE STATE-FILE

STATE-FILE: what is selected in every text, where that starts and ends, and
where the texts are in the window, as JSON, written anew several times a second.
"""
import json, os, sys

import gi

version, title, state = sys.argv[1:4]
gi.require_version("Gtk", version)
from gi.repository import GLib, Graphene, Gtk, Pango  # noqa: E402

FOUR = version == "4.0"

window = Gtk.Window(title=title)
window.set_default_size(560, 340)
entry = Gtk.Entry()
entry.set_text("héllo wíde wörld again")
label = Gtk.Label(label="Än label thät can be selected", selectable=True, xalign=0)
area = Gtk.TextView(monospace=True)
area.get_buffer().set_text("\n".join("line %d öf the text that is hére" % (i + 10) for i in range(40)))
scroller = Gtk.ScrolledWindow(vexpand=True)
texts = {"entry": entry, "label": label, "area": area}

box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=24, margin_start=20, margin_end=20, margin_top=12, margin_bottom=20)
if FOUR:
    scroller.set_child(area)
    for w in (entry, label, scroller):
        box.append(w)
    # in a page of a stack, like most apps: its margin must not count twice
    stack = Gtk.Stack()
    stack.add_named(box, "texts")
    window.set_child(stack)
    window.connect("close-request", lambda *_: loop.quit())
else:
    # a header bar, so that it draws its own frame and shadow like most apps
    window.set_titlebar(Gtk.HeaderBar(title=title, show_close_button=True))
    scroller.add(area)
    for w in (entry, label, scroller):
        box.pack_start(w, w is scroller, True, 0)
    window.add(box)
    window.connect("destroy", lambda *_: loop.quit())


def place(widget):
    """x, y, width, height in the window (GTK 3: in its surface, shadow included)."""
    if FOUR:
        known, r = widget.compute_bounds(window)
        return [r.origin.x, r.origin.y, r.size.width, r.size.height] if known else None
    x, y = widget.translate_coordinates(window, 0, 0)
    return [x, y, widget.get_allocated_width(), widget.get_allocated_height()]


def tips(widget, chosen):
    """Where the selection starts and ends in the window, to the pixel (GTK 4)."""
    if not FOUR or not chosen:
        return None
    if widget is area:
        def x(at):
            r = area.get_iter_location(area.get_buffer().get_iter_at_offset(at))
            return area, area.buffer_to_window_coords(Gtk.TextWindowType.WIDGET, r.x, r.y)[0]
    elif widget is label:
        def x(at):
            index = len(label.get_text()[:at].encode())
            return label, label.get_layout_offsets()[0] + label.get_layout().index_to_pos(index).x / Pango.SCALE
    else:
        text = widget.get_delegate()

        def x(at):
            return text, text.compute_cursor_extents(at)[0].origin.x
    found = []
    for at in chosen:
        inside, px = x(at)
        known, p = inside.compute_point(window, Graphene.Point().init(px, 0))
        found.append(p.x if known else None)
    return found


def tell():
    def ends(widget):
        found = (widget.get_buffer() if widget is area else widget).get_selection_bounds()
        if not found:
            return None
        return [i.get_offset() for i in found] if widget is area else list(found)[-2:]

    now = {name: {"selected": ends(w), "place": place(w), "tips": tips(w, ends(w))} for name, w in texts.items()}
    with open(state + ".new", "w") as f:
        json.dump(now, f)
    os.rename(state + ".new", state)
    return True


loop = GLib.MainLoop()
window.present() if FOUR else window.show_all()
GLib.timeout_add(80, tell)
loop.run()
