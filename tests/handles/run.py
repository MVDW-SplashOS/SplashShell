#!/usr/bin/env python3
"""The points at the ends of selected text (src/handles.rs), end to end: the
shell and a GTK app in a real Wayfire without a screen, a pointer that selects
and drags, and pictures of the result.

    cargo build && tests/handles/run.py

    --shell FILE     another splash-shell than target/debug/splash-shell
    --gtk 4.0        only with this version of GTK (3.0 and 4.0 are tried)
    -k WORD          only the tests with WORD in their name
    --out DIR        where pictures and logs go (default: thrown away)

Everything has directories, a D-Bus and a Wayfire of its own; nothing shows up
on the desktop it is started from. Needs Wayfire with its IPC plugins, the
SplashOS libadwaita, at-spi2-core and PyGObject.
"""
import argparse, json, os, shutil, signal, socket, struct, subprocess, sys, tempfile, time, traceback
from concurrent.futures import ThreadPoolExecutor

import gi

gi.require_version("Gdk", "4.0")
from gi.repository import Gdk  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
# the window of a point, and where in it the tip and the drop are
TIP = {"first": 31, "last": 1}
DROP = {"first": (22, 10), "last": (10, 10)}

INI = """[core]
plugins = ipc ipc-rules stipc autostart place foreign-toplevel
xwayland = false
preferred_decoration_mode = client
[autostart]
autostart_wf_shell = false
shell = {shell} > {home}/shell.log 2>&1
[output:HEADLESS-1]
mode = 1280x900@60000
position = 0,0
"""

# only what the accessibility bus needs: no portals, no other apps
BUS = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={home}/run</listen>
  <servicedir>{home}/services</servicedir>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"""


def until(what, seconds=5):
    """What `what` gives as soon as it is something; None when it takes too long."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            found = what()
        except (OSError, ValueError):
            found = None
        if found:
            return found
        time.sleep(0.05)
    return None


class Desktop:
    def __init__(self, shell, home):
        self.home, self.apps, self.pictures = home, [], 0
        path = lambda *p: os.path.join(home, *p)
        for d in ("run", "bin", "services", "config", "data"):
            os.makedirs(path(d), mode=0o700)
        shutil.copy("/usr/share/dbus-1/services/org.a11y.Bus.service", path("services"))
        # the wallpaper of the day stays away: no network, always the same picture
        with open(path("bin", "curl"), "w") as f:
            f.write("#!/bin/sh\nexit 1\n")
        os.chmod(path("bin", "curl"), 0o755)
        with open(path("wayfire.ini"), "w") as f:
            f.write(INI.format(shell=os.path.abspath(shell), home=home))
        with open(path("bus.conf"), "w") as f:
            f.write(BUS.format(home=home))
        self.socket = path("run", "wayfire-test.sock")
        self.env = {k: v for k, v in os.environ.items() if k in ("LD_LIBRARY_PATH", "LANG", "GSETTINGS_SCHEMA_DIR")}
        self.env.update({
            "HOME": home, "PATH": path("bin") + ":/usr/bin:/usr/sbin", "XDG_RUNTIME_DIR": path("run"),
            "XDG_CONFIG_HOME": path("config"), "XDG_DATA_HOME": path("data"), "XDG_CACHE_HOME": path("cache"),
            "XDG_CURRENT_DESKTOP": "SplashOS", "XDG_SESSION_TYPE": "wayland", "GSETTINGS_BACKEND": "memory",
            "GSK_RENDERER": "cairo", "GDK_BACKEND": "wayland", "LIBGL_ALWAYS_SOFTWARE": "1",
        })
        self.shell = [os.path.abspath(shell)]
        self.log = open(path("session.log"), "w")
        wayfire = dict(self.env, _WAYFIRE_SOCKET=self.socket, WLR_BACKENDS="headless", WLR_RENDERER="pixman",
                       WLR_LIBINPUT_NO_DEVICES="1", WLR_RENDERER_ALLOW_SOFTWARE="1")
        script = 'echo "$DBUS_SESSION_BUS_ADDRESS" > "$HOME/bus"; exec wayfire -c "$HOME/wayfire.ini"'
        self.session = subprocess.Popen(["dbus-run-session", "--config-file", path("bus.conf"), "--", "sh", "-c", script],
                                        env=wayfire, stdout=self.log, stderr=self.log, start_new_session=True)
        if not until(lambda: any(v["app-id"] == "splash-topbar" and v["mapped"] for v in self.views()), 40):
            logs = self.logs()
            self.stop()
            raise RuntimeError("the shell does not start:\n" + logs)
        self.env["DBUS_SESSION_BUS_ADDRESS"] = open(path("bus")).read().strip()
        self.env["WAYLAND_DISPLAY"] = next(f for f in os.listdir(path("run")) if f.startswith("wayland-") and not f.endswith(".lock"))

    def logs(self):
        text = ""
        for name in ("session.log", "shell.log"):
            f = os.path.join(self.home, name)
            text += "--- %s\n%s" % (name, "".join(open(f, errors="replace").readlines()[-40:]) if os.path.exists(f) else "")
        return text

    def stop(self):
        for p in self.apps:
            p.kill()
            p.wait()
        os.killpg(self.session.pid, signal.SIGTERM)
        try:
            self.session.wait(10)
        except subprocess.TimeoutExpired:
            os.killpg(self.session.pid, signal.SIGKILL)
        self.log.close()

    # ---- Wayfire ------------------------------------------------------------

    def call(self, method, **data):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(10)
            s.connect(self.socket)
            body = json.dumps({"method": method, "data": data}).encode()
            s.sendall(struct.pack("=I", len(body)) + body)
            size = struct.unpack("=I", s.recv(4, socket.MSG_WAITALL))[0]
            reply = json.loads(s.recv(size, socket.MSG_WAITALL))
        assert not (isinstance(reply, dict) and "error" in reply), (method, reply)
        return reply

    def views(self):
        return self.call("window-rules/list-views")

    def window(self, title):
        return next((v for v in self.views() if v["role"] == "toplevel" and v["mapped"] and v["title"] == title), None)

    def outputs(self):
        return {o["name"]: o for o in self.call("window-rules/list-outputs")}

    def move(self, x, y):
        self.call("stipc/move_cursor", x=x, y=y)
        time.sleep(0.03)

    def button(self, mode):
        self.call("stipc/feed_button", combo="BTN_LEFT", mode=mode)
        time.sleep(0.05)

    def click(self, at):
        self.move(*at)
        self.button("press")
        self.button("release")

    def drag(self, a, b, held=None):
        """From a to b; `held` runs there, with the button still down."""
        self.move(*a)
        self.button("press")
        for i in range(1, 9):
            self.move(a[0] + (b[0] - a[0]) * i / 8, a[1] + (b[1] - a[1]) * i / 8)
        try:
            return held() if held else None
        finally:
            self.button("release")
            time.sleep(0.4)

    def key(self, name):
        for down in (True, False):
            self.call("stipc/feed_key", key=name, state=down)
            time.sleep(0.03)

    # ---- the shell ------------------------------------------------------------

    def points(self):
        """Places of the points on the whole desktop, from left to right."""
        origin = {n: (o["geometry"]["x"], o["geometry"]["y"]) for n, o in self.outputs().items()}
        found = []
        for v in self.views():
            if v["app-id"] == "splash-text-handle" and v["mapped"]:
                ox, oy = origin[v["output-name"]]
                found.append((v["geometry"]["x"] + ox, v["geometry"]["y"] + oy))
        return sorted(found)

    def setting(self, key, value):
        file = os.path.join(self.home, "config/splashos/settings/com.splashos.Shell.json")
        os.makedirs(os.path.dirname(file), exist_ok=True)
        with open(file + ".new", "w") as f:
            json.dump({key: value}, f)
        os.rename(file + ".new", file)

    def picture(self):
        """The screen as (width, height, stride, RGBA bytes)."""
        folder = os.path.join(self.home, "Pictures/Screenshots")
        before = set(os.listdir(folder)) if os.path.isdir(folder) else set()
        subprocess.run(self.shell + ["--screenshot-screen"], env=self.env, timeout=20, check=True)
        new = until(lambda: [f for f in set(os.listdir(folder)) - before if f.endswith(".png")], 10)
        assert new, "no screenshot"

        def read():
            try:
                return Gdk.Texture.new_from_filename(os.path.join(folder, new[0]))
            except gi.repository.GLib.Error:  # not all of it is written yet
                return None

        texture = until(read, 10)
        assert texture, "a screenshot that cannot be read"
        down = Gdk.TextureDownloader.new(texture)
        down.set_format(Gdk.MemoryFormat.R8G8B8A8)
        data, stride = down.download_bytes()
        self.pictures += 1
        return texture.get_width(), texture.get_height(), stride, data.get_data()


class Texts:
    """The app of app.py, in the middle of the screen."""

    def __init__(self, desktop, gtk):
        self.d, self.gtk, self.title = desktop, gtk, "Texts " + gtk
        self.state = os.path.join(desktop.home, "state-%s.json" % gtk)
        self.start(self.title, self.state)
        assert until(lambda: self.read()["area"]["place"][2] > 100, 10), "the app does not say where its texts are"
        self.put(200, 150)

    def start(self, title, state):
        log = open(os.path.join(self.d.home, "app.log"), "a")
        app = subprocess.Popen([sys.executable, os.path.join(HERE, "app.py"), self.gtk, title, state],
                               env=self.d.env, stdout=log, stderr=log)
        self.d.apps.append(app)
        assert until(lambda: self.d.window(title), 20), "the app does not start:\n" + open(log.name).read()
        time.sleep(0.8)
        return app

    def read(self):
        with open(self.state) as f:
            return json.load(f)

    def selected(self, name):
        time.sleep(0.2)
        return self.read()[name]["selected"]

    def put(self, x, y, output=None):
        window = self.d.window(self.title)
        place = {"x": x, "y": y, "width": window["geometry"]["width"], "height": window["geometry"]["height"]}
        extra = {"output_id": self.d.outputs()[output]["id"]} if output else {}
        self.d.call("window-rules/configure-view", id=window["id"], geometry=place, **extra)
        time.sleep(0.6)

    def corner(self):
        """Where app.py counts from, on the whole desktop."""
        window = self.d.window(self.title)
        at = window["geometry" if self.gtk == "4.0" else "base-geometry"]
        screen = self.d.outputs()[window["output-name"]]["geometry"]
        return at["x"] + screen["x"], at["y"] + screen["y"]

    def spot(self, name, x, line=0):
        """A place `x` into a text."""
        cx, cy = self.corner()
        px, py, _, height = self.read()[name]["place"]
        return cx + px + x, cy + py + (9 + 18 * line if name == "area" else height / 2)

    def select(self, name, a=30, b=130, lines=(0, 0)):
        # GTK keeps the selection of a text when another one is clicked, and the
        # points stay with it: take it away where it is
        for text, now in self.read().items():
            if text == name or (now["selected"] and now["selected"][0] != now["selected"][1]):
                self.d.click(self.spot(text, 330, 5 if text == "area" else 0))
        assert until(lambda: not self.d.points()), "points without a selection"
        time.sleep(0.5)  # not a double click with the one before
        start, end = self.spot(name, a, lines[0]), self.spot(name, b, lines[1])
        self.d.drag(start, end)
        chosen = self.selected(name)
        assert chosen, "the mouse selects nothing in " + name
        self.expect(2)
        return chosen, start, end

    def expect(self, count):
        until(lambda: len(self.d.points()) == count)
        time.sleep(0.35)  # it stays that way
        points = self.d.points()
        assert len(points) == count, "%d points instead of %d: %s" % (len(points), count, points)
        return points

    def grab(self, end):
        """Where to take the point of an end."""
        x, y = self.expect(2)[0 if end == "first" else 1]
        return x + DROP[end][0], y + DROP[end][1]


def drops(picture, window, y):
    """Points that can be seen in a window at the height y: how many, and where.
    Counted from the pixels, so a window that is there but not drawn is no
    point, and one that should be gone but is still drawn is."""
    width, _, stride, data = picture
    found, run = [], 0
    for x in range(int(window["x"]), min(int(window["x"] + window["width"]), width) + 1):
        r, g, b = data[y * stride + x * 4:][:3] if x < width else (0, 0, 0)
        if b > 200 and r < 110 and b - r > 90:
            run += 1
        else:
            if run >= 6:
                found.append((x - run, x - 1))
            run = 0
    return found


# ---- the tests: each gets the app, on a screen of 1280 by 900 -----------------


def test_points_at_both_ends(t):
    for name in ("entry", "label", "area"):
        _, start, end = t.select(name)
        first, last = t.d.points()
        assert abs(first[0] + TIP["first"] - start[0]) < 14, (name, first, start)
        assert abs(last[0] + TIP["last"] - end[0]) < 14, (name, last, end)
        exact = t.read()[name]["tips"]
        if exact:  # (a whole character is chosen, so the pointer is only near it)
            found = [first[0] + TIP["first"] - t.corner()[0], last[0] + TIP["last"] - t.corner()[0]]
            assert all(abs(a - b) <= 2 for a, b in zip(found, exact)), (name, "points at", found, "selected", exact)
        for x, y in (first, last):
            assert 0 < y + DROP["first"][1] - start[1] < 40, (name, "not below the text", y, start)


def dragged(t, name, end):
    """Drags one end, and looks at the screen while it is held."""
    before, *_ = t.select(name, 30, 90)
    a = t.grab(end)
    window = t.d.window(t.title)["geometry"]
    way = 48  # the point stops where the text does, so not too far

    def held():
        time.sleep(0.5)
        return drops(t.d.picture(), window, int(a[1]))

    assert len(drops(t.d.picture(), window, int(a[1]))) == 2, "not two points to begin with"
    seen = t.d.drag(a, (a[0] + way, a[1]), held)
    assert len(seen) == 2, "%d points while the %s one of the %s is held: %s" % (len(seen), end, name, seen)
    held_one = seen[0 if end == "first" else 1]
    assert abs(sum(held_one) / 2 - (a[0] + way)) < 16, "the held point is not under the pointer: %s" % (seen,)

    after = t.selected(name)
    if end == "first":
        assert after[1] == before[1] and after[0] > before[0], (before, after)
    else:
        assert after[0] == before[0] and after[1] > before[1], (before, after)
    t.expect(2)
    seen = drops(t.d.picture(), window, int(a[1]))
    assert len(seen) == 2, "%d points after letting go: %s" % (len(seen), seen)


def test_two_points_while_the_last_one_is_held(t):
    for name in ("entry", "label", "area"):
        dragged(t, name, "last")


def test_two_points_while_the_first_one_is_held(t):
    for name in ("entry", "label", "area"):
        dragged(t, name, "first")


def test_the_ends_do_not_cross(t):
    for name in ("entry", "area"):
        (start, _), *_ = t.select(name)
        a = t.grab("last")
        t.d.drag(a, (t.spot(name, 6)[0], a[1]))
        assert t.selected(name) == [start, start + 1], t.selected(name)


def test_over_several_lines(t):
    before, *_ = t.select("area", 60, 150, (1, 3))
    a = t.grab("last")
    ys = sorted(y for _, y in t.d.points())
    assert 20 < ys[1] - ys[0] < 60, ys
    t.d.drag(a, (a[0] + 20, a[1] + 36))
    after = t.selected("area")
    assert after[0] == before[0] and after[1] > before[1] + 40, (before, after)
    t.expect(2)


def test_along_with_the_window(t):
    t.select("area")
    before = t.expect(2)
    x, y = t.corner()
    t.put(320, 260)
    dx, dy = (a - b for a, b in zip(t.corner(), (x, y)))
    assert (dx, dy) != (0, 0)
    want = [(px + dx, py + dy) for px, py in before]
    until(lambda: t.d.points() == want)
    assert t.expect(2) == want, (want, t.d.points())


def test_gone_behind_another_window(t):
    t.select("label")
    other = t.start("Another one", os.path.join(t.d.home, "another.json"))
    t.expect(0)
    other.kill()
    assert until(lambda: not t.d.window("Another one"))


def test_switched_off_in_settings(t):
    t.select("entry")
    t.d.setting("text-handles", False)
    try:
        t.expect(0)
        t.d.click(t.spot("entry", 330))
        time.sleep(0.5)
        t.d.drag(t.spot("entry", 30), t.spot("entry", 130))
        assert t.selected("entry")
        time.sleep(0.5)
        t.expect(0)
    finally:
        t.d.setting("text-handles", True)
        time.sleep(1.5)
    t.select("entry")


def test_gone_after_typing(t):
    t.select("entry")
    t.d.key("KEY_X")
    t.expect(0)


def test_on_a_second_monitor(t):
    if "HEADLESS-2" not in t.d.outputs():
        t.d.call("wayfire/create-headless-output", width=1000, height=700)
        assert until(lambda: len(t.d.outputs()) == 2)
        time.sleep(1)
    second = next(n for n in t.d.outputs() if n != "HEADLESS-1")
    t.put(150, 120, second)
    try:
        assert t.d.window(t.title)["output-name"] == second
        before, start, _ = t.select("area")
        assert abs(t.d.points()[0][0] + TIP["first"] - start[0]) < 14, (t.d.points(), start)
        a = t.grab("last")
        t.d.drag(a, (a[0] + 48, a[1]))
        after = t.selected("area")
        assert after[0] == before[0] and after[1] > before[1], (before, after)
    finally:
        t.put(200, 150, "HEADLESS-1")


def session(args, gtk, tests):
    """All the tests with one version of GTK, on a desktop of their own; the failed ones."""
    failed = []
    with tempfile.TemporaryDirectory(prefix="handles-", ignore_cleanup_errors=True) as home:
        try:
            desktop = Desktop(args.shell, home)
        except Exception as e:
            print("FAIL  GTK %s: %s" % (gtk, e), flush=True)
            return ["GTK %s: does not start" % gtk]
        try:
            texts = Texts(desktop, gtk)
            for name, test in tests:
                began = time.monotonic()
                try:
                    test(texts)
                    print("ok    GTK %s: %s (%.0f s)" % (gtk, name, time.monotonic() - began), flush=True)
                except Exception:
                    failed.append("GTK %s: %s" % (gtk, name))
                    print("FAIL  GTK %s: %s\n%s" % (gtk, name, traceback.format_exc()), flush=True)
        except Exception:
            print("FAIL  GTK %s: does not start\n%s\n%s" % (gtk, traceback.format_exc(), desktop.logs()), flush=True)
            failed.append("GTK %s: does not start" % gtk)
        finally:
            desktop.stop()
            if args.out:
                keep = os.path.join(args.out, "gtk-" + gtk)
                os.makedirs(keep, exist_ok=True)
                for name in ("session.log", "shell.log", "app.log"):
                    if os.path.exists(os.path.join(home, name)):
                        shutil.copy(os.path.join(home, name), keep)
                shots = os.path.join(home, "Pictures/Screenshots")
                if os.path.isdir(shots):
                    shutil.copytree(shots, os.path.join(keep, "pictures"), dirs_exist_ok=True)
    return failed


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--shell", default=os.path.join(HERE, "../../target/debug/splash-shell"))
    parser.add_argument("--gtk", choices=("3.0", "4.0"), action="append")
    parser.add_argument("-k", dest="word", default="")
    parser.add_argument("--out")
    args = parser.parse_args()

    tests = [(n[5:].replace("_", " "), f) for n, f in globals().items() if n.startswith("test_")]
    tests = [(n, f) for n, f in tests if args.word in n]
    versions = args.gtk or ["4.0", "3.0"]
    with ThreadPoolExecutor(len(versions)) as pool:
        failed = sum(pool.map(lambda gtk: session(args, gtk, tests), versions), [])
    if failed:
        raise SystemExit("%d failed:\n  %s" % (len(failed), "\n  ".join(failed)))
    print("all passed" if tests else "no such test")


if __name__ == "__main__":
    main()
