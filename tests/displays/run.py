#!/usr/bin/env python3
"""The splash-displays plugin in a real Wayfire: headless monitors, pointer
motion through Wayfire's stipc plugin, everything else over IPC.

    ninja -C plugin/build && tests/displays/run.py [--root /mnt/splashos]

--root: run Wayfire of a SplashOS image (read-only, through bubblewrap)
instead of the installed one. Takes a few seconds, shows nothing.
"""
import argparse, json, os, shutil, socket, struct, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN = os.path.join(HERE, "..", "..", "plugin")

INI = """[core]
plugins = splash-displays ipc ipc-rules stipc
xwayland = false
[workarounds]
config_reload_delay = 0
%s
"""


class Wayfire:
    def __init__(self, args, home, extra=""):
        self.home = home
        self.sock = os.path.join(home, "run", "wayfire-test.sock")
        os.makedirs(os.path.join(home, "run"), mode=0o700, exist_ok=True)
        os.makedirs(os.path.join(home, "xml"), exist_ok=True)
        shutil.copy(os.path.join(PLUGIN, "splash-displays.xml"), os.path.join(home, "xml"))
        os.makedirs(os.path.join(home, "so"), exist_ok=True)
        shutil.copy(os.path.join(args.build, "libsplash-displays.so"), os.path.join(home, "so"))
        # stands in for the shell: notes what it is told
        os.makedirs(os.path.join(home, "bin"), exist_ok=True)
        with open(os.path.join(home, "bin", "splash-shell"), "w") as f:
            f.write('#!/bin/sh\necho "$@" >> %s/shell.log\n' % home)
        os.chmod(os.path.join(home, "bin", "splash-shell"), 0o755)
        with open(os.path.join(home, "wayfire.ini"), "w") as f:
            f.write(INI % extra)
        env = {
            "HOME": home, "XDG_RUNTIME_DIR": os.path.join(home, "run"),
            "PATH": os.path.join(home, "bin") + ":/usr/bin:/usr/sbin",
            "WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1", "WLR_RENDERER_ALLOW_SOFTWARE": "1",
            "LIBGL_ALWAYS_SOFTWARE": "1", "_WAYFIRE_SOCKET": self.sock,
            "WAYFIRE_PLUGIN_PATH": os.path.join(home, "so"), "WAYFIRE_PLUGIN_XML_PATH": os.path.join(home, "xml"),
        }
        cmd = ["wayfire", "-c", os.path.join(home, "wayfire.ini")]
        if args.root:
            cmd = ["bwrap", "--ro-bind", args.root, "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
                   "--bind", home, home, "--unshare-net", "--unshare-pid", "--die-with-parent"] + cmd
        self.log = open(os.path.join(home, "wayfire.log"), "a")
        self.proc = subprocess.Popen(cmd, env=env, stdout=self.log, stderr=self.log)
        self.wait(lambda: self.call("list-methods") is not None, 20)

    def wait(self, what, seconds=5):
        end = time.monotonic() + seconds
        while True:
            try:
                if what():
                    return
            except OSError:
                pass
            if self.proc.poll() is not None:
                raise SystemExit("Wayfire ended, see %s/wayfire.log" % self.home)
            assert time.monotonic() < end, "timed out"
            time.sleep(0.05)

    def call(self, method, data=None):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(5)
            s.connect(self.sock)
            body = json.dumps({"method": method, "data": data or {}}).encode()
            s.sendall(struct.pack("=I", len(body)) + body)
            head = s.recv(4, socket.MSG_WAITALL)
            return json.loads(s.recv(struct.unpack("=I", head)[0], socket.MSG_WAITALL))

    def ok(self, method, data=None):
        r = self.call(method, data)
        assert r.get("result") == "ok", (method, r)
        return r

    def get(self):
        r = self.ok("splash-displays/get")
        return r, {m["connector"]: m for m in r["monitors"]}

    def add(self, w, h):
        name = self.ok("wayfire/create-headless-output", {"width": w, "height": h})["output"]["name"]
        self.wait(lambda: name in self.get()[1])
        time.sleep(0.1)
        return name

    def move(self, dx, dy):
        x, y = self.pos()
        self.ok("stipc/move_cursor", {"x": x + dx, "y": y + dy})
        return self.pos()

    def place(self, x, y):
        """move_cursor is a relative motion too: get there in steps"""
        for _ in range(60):
            cx, cy = self.pos()
            if abs(cx - x) < 0.01 and abs(cy - y) < 0.01:
                return
            self.ok("stipc/move_cursor", {"x": x, "y": y})
        raise AssertionError("pointer stays at %s, not %s" % (self.pos(), (x, y)))

    def pos(self):
        p = self.call("window-rules/get_cursor_position")["pos"]
        return p["x"], p["y"]

    def saved(self):
        try:
            with open(os.path.join(self.home, ".config/splashos/displays.json")) as f:
                return json.load(f)
        except FileNotFoundError:
            return None

    def shell_log(self):
        try:
            return open(os.path.join(self.home, "shell.log")).read()
        except FileNotFoundError:
            return ""

    def stop(self):
        # Wayfire itself, not the bubblewrap around it: it has to end well
        pid = self.proc.pid
        while open("/proc/%d/comm" % pid).read().strip() != "wayfire":
            pid = int(subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()[0])
        os.kill(pid, 15)
        try:
            code = self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            raise AssertionError("Wayfire did not stop")
        self.log.close()
        return code


def near(a, b, eps=1.5):
    assert abs(a - b) <= eps, (a, b)


def test_all(args, home):
    w = Wayfire(args, home)
    try:
        # one monitor is there from the start
        first = w.get()[1]
        a = next(iter(first))
        w.ok("splash-displays/apply", {"monitors": [{"connector": a, "width": 1920, "height": 1080, "inches": 27}]})
        assert w.saved()["layouts"], "saved at once without confirm"

        # a second one: 27" with more pixels, in a row with the first
        b = w.add(2560, 1440)
        r, m = w.get()
        assert r["primary"] == a and r["natural_pointer"] is True and not r["pending"]
        # headless monitors do not say how big they are
        assert m[b]["inches"] is None and m[b]["reported_inches"] is None
        near(m[b]["assumed_inches"], 30.6, 0.1)
        near(m[b]["x"], 597.7, 1)
        # Wayfire forgot the first one's mode with its own set: arrange both
        w.ok("splash-displays/apply", {"primary": b, "monitors": [
            {"connector": a, "width": 1920, "height": 1080, "x": 0, "y": 0},
            {"connector": b, "width": 2560, "height": 1440, "x": 598, "y": 0, "inches": 27}]})
        r, m = w.get()
        near(m[b]["y"], 0, 0.5)
        assert m[a]["geometry"] == {"x": 0, "y": 180, "width": 1920, "height": 1080}, m[a]
        assert m[b]["geometry"] == {"x": 1920, "y": 0, "width": 2560, "height": 1440}, m[b]
        w.wait(lambda: "--displays-changed" in w.shell_log())

        # the pointer keeps its height on the desk, both ways
        for part in (0.02, 0.25, 0.5, 0.75, 0.98):
            w.place(1915, 180 + part * 1080)
            x, y = w.move(20, 0)
            assert x >= 1920, x
            near(y / 1440, part, 0.002)
            w.place(1925, part * 1440)
            x, y = w.move(-20, 0)
            assert x < 1920, x
            near((y - 180) / 1080, part, 0.002)
        # and its speed: 100 counts are the same distance on both
        w.place(2500, 700)
        near(w.move(100, 0)[0], 2600)
        w.place(500, 700)
        near(w.move(100, 0)[0], 575)

        # switched off, it is Wayfire's plain pixel layout again
        w.ok("splash-displays/set-natural-pointer", {"enabled": False})
        assert w.saved()["natural_pointer"] is False
        w.place(1915, 200)
        x, y = w.move(20, 0)
        near(y, 200)
        w.ok("splash-displays/set-natural-pointer", {"enabled": True})

        # scale: both 1920x1080 in logical pixels, so side by side exactly
        w.ok("splash-displays/apply", {"match_scale": True, "monitors": [{"connector": b, "scale": 4 / 3}]})
        r, m = w.get()
        assert r["match_scale"] is True
        assert m[b]["geometry"] == {"x": 1920, "y": 0, "width": 1920, "height": 1080}, m[b]
        assert m[a]["geometry"]["y"] == 0

        # below, rotated
        w.ok("splash-displays/apply", {"monitors": [{"connector": b, "scale": 1, "transform": "90", "x": 0, "y": 336}]})
        g = w.get()[1][b]["geometry"]
        assert (g["width"], g["height"]) == (1440, 2560) and g["y"] == 1080, g

        # an unconfirmed change goes back by itself, and is not saved
        file = w.saved()
        w.ok("splash-displays/apply", {"confirm": 1, "monitors": [{"connector": b, "enabled": False}]})
        r, m = w.get()
        assert r["pending"] and not m[b]["enabled"] and w.saved() == file
        w.wait(lambda: w.get()[1][b]["enabled"], 4)
        assert not w.get()[0]["pending"] and w.get()[1][b]["geometry"] == g and w.saved() == file
        # by hand
        w.ok("splash-displays/apply", {"confirm": 20, "primary": a, "monitors": [{"connector": b, "scale": 2}]})
        w.ok("splash-displays/revert")
        r, m = w.get()
        assert m[b]["scale"] == 1 and r["primary"] == b
        # confirmed
        w.ok("splash-displays/apply", {"confirm": 1, "monitors": [{"connector": b, "transform": "normal", "x": 598, "y": 0}]})
        w.ok("splash-displays/confirm")
        time.sleep(1.3)
        assert w.get()[1][b]["transform"] == "normal"
        assert w.call("splash-displays/confirm").get("error")

        # nonsense is refused and changes nothing
        before = w.get()
        for bad in ({}, {"monitors": [{"connector": "nope"}]}, {"monitors": [{"connector": a, "scale": 0}]},
                    {"monitors": [{"connector": a, "inches": 900}]},
                    {"monitors": [{"connector": a, "enabled": False}, {"connector": b, "enabled": False}]}):
            assert w.call("splash-displays/apply", bad).get("error"), bad
        assert w.get() == before

        # mirrored and back
        w.ok("splash-displays/apply", {"mirror": True, "primary": a, "monitors": []})
        r, m = w.get()
        assert r["mirror"] and "geometry" not in m[b] and m[a]["geometry"]["x"] == 0
        w.ok("splash-displays/apply", {"mirror": False, "monitors": []})
        r, m = w.get()
        assert not r["mirror"] and m[b]["geometry"]["width"] == 2560, m[b]

        # one off; what is saved for the next login
        w.ok("splash-displays/apply", {"primary": b, "monitors": [{"connector": a, "enabled": False}]})
        assert [n for n, x in w.get()[1].items() if x["enabled"]] == [b]
        assert len(w.saved()["layouts"]) == 2
    finally:
        code = w.stop()
    assert code == 0, code

    # the next login: size and layout are there from the start, and every
    # set of monitors has its own
    w = Wayfire(args, home)
    try:
        r, m = w.get()
        assert list(m) == [a] and m[a]["inches"] == 27 and m[a]["width"] == 1920 and m[a]["enabled"], m
        assert w.add(2560, 1440) == b
        w.wait(lambda: w.get()[0]["primary"] == b)
        assert not w.get()[1][a]["enabled"]
        # unplugged while it is the only one on: the other comes back on
        w.ok("wayfire/destroy-headless-output", {"output": b})
        w.wait(lambda: list(w.get()[1]) == [a] and "geometry" in w.get()[1][a])
        r, m = w.get()
        assert m[a]["enabled"] and r["primary"] == a and m[a]["geometry"]["width"] == 1920, r
        # and plugged in again
        assert w.add(2560, 1440) != a
    finally:
        code = w.stop()
    assert code == 0, code

    # a broken file is not fatal; positions in wayfire.ini count for
    # monitors nobody arranged in Settings
    with open(os.path.join(home, ".config/splashos/displays.json"), "w") as f:
        f.write("{ not json")
    w = Wayfire(args, home, "[output:%s]\nposition = 0, 0\n[output:%s]\nposition = 0, 720\n" % (a, b))
    try:
        assert w.get()[1][a]["inches"] is None
        w.add(1280, 720)
        r, m = w.get()
        assert m[b]["geometry"]["y"] == 720 and m[b]["x"] == m[a]["x"] and m[b]["y"] > m[a]["y"], m
    finally:
        code = w.stop()
    assert code == 0, code


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--root", help="SplashOS image to take Wayfire from")
    p.add_argument("--build", default=os.path.join(PLUGIN, "build"))
    p.add_argument("--keep", action="store_true", help="keep the scratch directory")
    args = p.parse_args()
    home = tempfile.mkdtemp(prefix="splash-displays-")
    try:
        test_all(args, home)
        print("ok")
    except BaseException:
        args.keep = True
        print("scratch directory: " + home, file=sys.stderr)
        raise
    finally:
        if not args.keep:
            shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    main()
