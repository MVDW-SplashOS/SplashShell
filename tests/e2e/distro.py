"""End-to-end tests of SplashOS as a whole: what is in the image, together.

suite.py walks the desktop shell; these suites start the same image as a new
computer would (an empty data disk, no fixtures) and use the rest of it:

  system  the first start, services, network, the registry, what a restart
          keeps and what it takes back, switching off
  apps    every app in the image opens a window with something in it
  work    a day's work: write and save a text, run a command, open a page
          that runs a script, play a sound, choose a file, calculate

Each runs in a VM of its own, so they can run at the same time.
"""

from __future__ import annotations

import json
import re
import time
from pathlib import Path

from suite import GUEST_FUNCS, GUEST_WFIPC, H, PASSWORD, USER, W, Skip, Suite
from vm import SLOW, wait_for

HOME = f"/home/{USER}"

# What the accessibility bus (what a screen reader hears) says about the
# windows: every name and text. For a guest process of the user's session.
GUEST_TEXTS = r"""#!/usr/bin/env python3
import sys, gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
Atspi.init(); Atspi.set_timeout(20000, 30000)
def walk(a, depth=0):
    try:
        for s in {a.get_name(), a.get_text_iface() and Atspi.Text.get_text(a, 0, -1)}:
            if s: print(s)
        n = a.get_child_count()
    except Exception: return
    for i in range(min(n, 400)):
        try: c = a.get_child_at_index(i)
        except Exception: continue
        if c and depth < 60: walk(c, depth + 1)
d = Atspi.get_desktop(0)
for i in range(d.get_child_count()):
    a = d.get_child_at_index(i)
    try: name = a.get_name() or ""
    except Exception: continue
    if sys.argv[1] in name: walk(a)
"""

PAGE = """<!doctype html><title>SplashOS e2e</title><body style="background:#264">
<h1>The page</h1><script>fetch("/script-ran?" + 6 * 7)</script>"""

GUEST_SERVER = r"""import http.server
class H(http.server.SimpleHTTPRequestHandler):
    def log_message(self, f, *a): open("/tmp/web/log", "a").write(f % a + "\n")
http.server.ThreadingHTTPServer(("127.0.0.1", 8000), H).serve_forever()
"""

# nothing of this may ever be in the journal
CRASHES = (r"panicked at|segfault at|dumped core|general protection|traps: |invalid opcode|kernel BUG|"
           r"Oops:|Call Trace|Out of memory: Killed|soft lockup")
# a service that others waited for in vain: 25 s of nothing, for the user too
WAITED = r"Timeout was reached|start operation timed out|Failed to activate service .* timed out"


class Distro(Suite):
    """What the suites share."""

    PREREQUISITES = {"test_first_start", "test_login"}

    def __init__(self, vm, out: Path, image: dict | None = None):
        super().__init__(vm, out)
        self.image = image or {}

    def connect(self):
        """The serial shell, after every start."""
        self.sh.wait_ready(timeout=120)
        self.sh.run(GUEST_FUNCS, check=True)
        self.sh.write_file("/run/e2e-wfipc.py", GUEST_WFIPC)
        self.sh.write_file("/run/e2e-texts.py", GUEST_TEXTS)
        wait_for(lambda: self.sh.out("systemctl list-jobs --no-legend") == "", 90, 1, "the start to finish")

    def journal(self, pattern: str) -> str:
        return self.sh.out(f"journalctl -b --no-pager -o short-monotonic | grep -E {json.dumps(pattern)} | "
                           "grep -v e2e | cut -c1-300 | head -n 20", timeout=60)

    def test_first_start(self):
        self.connect()
        self.facts["started_s"] = round(self.vm.since_boot(), 1)
        self.wait_login_screen()
        self.facts["login_screen_s"] = round(self.vm.since_boot(), 1)
        self.shot("login-screen")

    def test_login(self):
        """One account: its password field has the focus, so type and be in."""
        t0 = time.monotonic()
        self.qmp.type_text(PASSWORD + "\n")
        wait_for(lambda: self.sh.out("shell_pid"), 60, 1, "the shell in the session")
        wait_for(lambda: self.sh.ok("wfipc list-methods >/dev/null"), 60, 1, "Wayfire")

        def shown():
            r = self.wfipc("window-rules/list-views")
            return any(v.get("app-id") == "splash-topbar" and v.get("mapped") for v in r if isinstance(v, dict))

        wait_for(shown, 60, 1, "the top bar")
        self.facts["login_to_desktop_s"] = round(time.monotonic() - t0, 1)
        self.wait_overview_drawn()
        self.stable_screen(30, "the login animation")
        self.shot("after-login")
        self.qmp.keys("esc")
        wait_for(lambda: not self.overview_active(), 20, 0.5, "Escape to close the overview")
        self.facts["shell_pid"] = self.sh.out("shell_pid")
        self.facts["desktop"] = True
        self.no_key_repeat()

    # ---- windows ---------------------------------------------------------

    def as_user_bg(self, name: str, command: str):
        """Starts a program in the user's session."""
        self.sh.run(f"as_user_bg e2e-{name} {command}", check=True)

    def window(self, needle: str, timeout: float = 60) -> dict:
        """The window of an app, once there is something in it."""
        view = self.wait_view(needle.lower(), timeout)

        def drawn():
            v = next((v for v in self.views() if v["id"] == view["id"]), None)
            assert v, f"the window of {needle} closed again: " + self.sh.out("tail -n 5 /tmp/e2e-*.log")
            g = v["geometry"]
            box = dict(x0=max(g["x"], 0) + 8, y0=max(g["y"], 0) + 8,
                       x1=min(g["x"] + g["width"], W) - 8, y1=min(g["y"] + g["height"], H) - 8)
            return v if self.qmp.screenshot().distinct_colors(**box) >= 12 else None

        view = wait_for(drawn, 40, 1, f"something in the window of {needle}")
        self.stable_screen(20, f"the window of {needle} to come to rest")
        return view

    def close_view(self, view: dict):
        """Asks again, as a user would: the first time can close a dialog
        (the welcome of a new user) and not the window."""
        asked = [0.0]

        def gone():
            if view["id"] not in {v["id"] for v in self.views()}:
                return True
            if time.monotonic() - asked[0] > 5:
                asked[0] = time.monotonic()
                self.wfipc("window-rules/close-view", {"id": view["id"]})
            return False

        wait_for(gone, 30, 0.5, f"{view.get('app-id')} to close")

    def texts(self, app: str) -> str:
        return self.as_user(f"python3 /run/e2e-texts.py {app}", timeout=60)[1]

    def wait_text(self, app: str, text: str, timeout: float = 30):
        seen = [""]

        def there():
            seen[0] = self.texts(app)
            return text in seen[0]

        try:
            wait_for(there, timeout, 1, f"{text!r} in {app}")
        except TimeoutError as e:
            raise AssertionError(f"{e}; it says: {seen[0][:600]!r}") from None

    # ---- at the end of every suite -----------------------------------------

    def test_nothing_crashed(self):
        found = self.journal(CRASHES)
        assert not found, f"crashes in the journal:\n{found}"
        if self.facts.get("desktop"):
            assert self.sh.out("shell_pid") == self.facts["shell_pid"], "the shell started again"

    def test_nothing_waited_in_vain(self):
        found = self.journal(WAITED)
        assert not found, f"services that did not answer:\n{found}"


class System(Distro):
    # active on every computer, with or without the hardware
    SERVICES = ("greetd", "dbus", "NetworkManager", "systemd-resolved", "systemd-logind", "systemd-journald",
                "systemd-udevd", "udisks2", "upower", "accounts-daemon", "avahi-daemon")

    def test_no_failed_services(self):
        failed = self.sh.out("systemctl --failed --no-legend --plain | cut -d' ' -f1").split()
        if any("cups" in p for p in self.image.get("unreadable", [])):
            # (an image made without root has no cupsd: image.py)
            failed = [u for u in failed if not u.startswith("cups")]
        # (fetches the picture of the day; the VM's network leads nowhere)
        failed = [u for u in failed if u != "splash-greeter-wallpaper.service"]
        assert not failed, "failed: " + ", ".join(failed) + "\n" + self.sh.out(
            f"journalctl -b --no-pager -n 15 {' '.join('-u ' + u for u in failed)}")
        off = [s for s in self.SERVICES if not self.sh.ok(f"systemctl is-active -q {s}")]
        assert not off, f"not running: {off}"
        assert self.sh.out("systemctl get-default") == "graphical.target"

    def test_data_disk_was_filled(self):
        """The first start seeds /var, with a private home, on the data disk."""
        assert self.sh.out("findmnt -no SOURCE /var") == "/dev/vdb", self.sh.out("findmnt /var")
        assert self.sh.ok("test -e /var/.splashos-initialized")
        assert self.sh.out(f"stat -Lc '%U %a' {HOME}") == f"{USER} 700"
        assert self.sh.out("readlink -f /home") == "/var/home"

    def test_image_is_the_one_under_test(self):
        want = self.image.get("version")
        if not want:
            raise Skip("no image.json")
        assert self.sh.out(". /etc/os-release; echo $IMAGE_VERSION") == want
        assert self.sh.out("uname -r") == self.image["kernel"]

    def test_network(self):
        """A network cable is all it takes."""
        wait_for(lambda: "connected" in self.sh.out("nmcli -t -f STATE general").split(":")[0].split(), 45, 1,
                 "NetworkManager to connect")
        # (the VM's network hands out an address, and leads nowhere)
        assert "10.0.2.15" in self.sh.out("ip -4 -o address"), self.sh.out("ip address")
        assert "nameserver 127.0.0.53" in self.sh.out("cat /etc/resolv.conf"), self.sh.out("cat /etc/resolv.conf")

    def test_passwords(self):
        """The password of an account, and only that one, is taken (PAM)."""
        # (as an account that has to ask, on a terminal: su asks there)
        check = """python3 - <<'X'
import os, pty, time
def go(password):
    pid, tty = pty.fork()
    if pid == 0:
        os.setgroups([]); os.setgid(65534); os.setuid(65534)
        os.execvp("sh", ["sh", "-c", "su splash -c id; true"])
    said, sent = b"", False
    try:
        while True:
            said += os.read(tty, 999)
            if b"assword" in said and not sent:
                time.sleep(0.5); os.write(tty, password + b"\\n"); sent = True
    except OSError: pass
    os.waitpid(pid, 0)
    return sent and b"uid=1000" in said
print("checked", go(b"splash"), go(b"wrong"))
X"""
        out = self.sh.out(check, timeout=60)
        assert "checked True False" in out, out

    def test_registry(self):
        """A setting changes its file; the restart below must keep it."""
        listed = self.sh.out("registry list /kernel | grep -v '^#' | head -n 40")
        assert listed, "the registry has no kernel settings"
        found = self.sh.out("registry search swappiness")
        m = re.search(r"(/\S*swappiness)", found)
        assert m, f"no swappiness in the registry: {found}\n{listed}"
        path = m[1]
        before = self.sh.out("cat /proc/sys/vm/swappiness")
        value = "37" if before != "37" else "38"
        rc, out = self.sh.run(f"registry set {path} {value}")
        assert rc == 0, out
        assert self.sh.out("cat /proc/sys/vm/swappiness") == value, out
        self.facts["registry_path"], self.facts["registry_value"] = path, value

    def test_restart(self):
        """/var (and /home) keep what is written; the system is as new."""
        self.sh.run(f"echo kept > {HOME}/e2e-kept; echo gone > /etc/e2e-gone; echo gone > /usr/e2e-gone; sync", check=True)
        machine, boot = self.sh.out("cat /etc/machine-id"), self.sh.out("cat /proc/sys/kernel/random/boot_id")
        self.sh._send("systemctl reboot\n")

        def again():
            try:
                return self.sh.run("cat /proc/sys/kernel/random/boot_id", timeout=3)[1].strip() not in ("", boot)
            except TimeoutError:
                return False

        try:
            wait_for(again, 120 / SLOW, 1, "the restart")  # two minutes, emulated too
        except TimeoutError:
            # QEMU without KVM now and then stays halted after the kernel's
            # "machine restart"; the shutdown before it is what counts here
            if SLOW == 1:
                raise
            self.facts["restart"] = "QEMU had to be reset by the test"
            self.qmp.execute("system_reset")
            wait_for(again, 120, 1, "the restart")
        self.connect()
        assert self.sh.out("cat /proc/sys/kernel/random/boot_id") != boot, "it did not restart"
        assert self.sh.out(f"cat {HOME}/e2e-kept") == "kept", "the home folder lost a file"
        left = self.sh.out("ls /etc/e2e-gone /usr/e2e-gone 2>/dev/null")
        assert not left, f"the restart did not take back {left}"
        self.facts["same_machine_id"] = str(self.sh.out("cat /etc/machine-id") == machine)
        self.test_no_failed_services()
        if "registry_path" in self.facts:
            got = self.sh.out("cat /proc/sys/vm/swappiness")
            assert got == self.facts["registry_value"], f"the registry's setting is {got} after a restart"
        self.wait_login_screen()
        self.shot("after-restart")

    def test_switch_off(self):
        self.collect_guest_logs()
        self.sh._send("systemctl poweroff\n")
        wait_for(lambda: not self.vm.alive(), 60, 1, "the computer to switch off")
        self.powered_off = True

    TESTS = ["test_first_start", "test_no_failed_services", "test_data_disk_was_filled",
             "test_image_is_the_one_under_test", "test_network", "test_passwords", "test_registry",
             "test_nothing_crashed", "test_restart", "test_nothing_waited_in_vain", "test_switch_off"]
    PREREQUISITES = {"test_first_start"}


class Apps(Distro):
    """One test for each app, found in the image: a new app is tested too."""

    # (app-id of the window where it is not the name of the .desktop file)
    WINDOW: dict[str, str] = {}

    def test_every_app_opens(self):
        apps = self.sh.out("grep -L '^NoDisplay=true' /usr/share/applications/com.splashos.*.desktop").split()
        assert len(apps) >= 10, f"only {apps}"
        wrong = []
        for path in apps:
            app = path.rsplit("/", 1)[1].removesuffix(".desktop")
            name = app.rsplit(".", 1)[1]
            t0 = time.monotonic()
            try:
                self.as_user_bg(name, f"gio launch {path}")
                view = self.window(self.WINDOW.get(app, app))
                self.shot(f"app-{name}")
                title = view.get("title") or ""
                self.close_view(view)
                self.close_all_views()
                print(f"        {name}: {title!r} in {time.monotonic() - t0:.0f} s", flush=True)
            except Exception as e:
                self.shot(f"app-{name}-FAILED")
                wrong.append(f"{name}: {e}")
                print(f"        {name}: {e}", flush=True)
                for v in self.views():
                    self.sh.run(f"kill {v['pid']}")
                time.sleep(2)
        assert not wrong, "\n".join(wrong)

    TESTS = ["test_first_start", "test_login", "test_every_app_opens", "test_nothing_crashed",
             "test_nothing_waited_in_vain"]


class Work(Distro):
    def test_terminal_runs_a_command(self):
        self.as_user_bg("terminal", "splash-terminal")
        view = self.window("com.splashos.Terminal")
        self.qmp.type_text(f"echo typed in the terminal > {HOME}/ran.txt\n")
        wait_for(lambda: self.sh.out(f"cat {HOME}/ran.txt 2>/dev/null") == "typed in the terminal", 20, 0.5,
                 "what was typed to run")
        self.shot("terminal")
        self.close_view(view)

    def test_text_editor_saves(self):
        self.sh.run(f"su {USER} -c 'echo second line > {HOME}/note.txt'", check=True)
        self.as_user_bg("editor", f"splash-text-editor {HOME}/note.txt")
        view = self.window("com.splashos.TextEditor")
        self.qmp.type_text("first line\n")
        self.qmp.keys("ctrl", "s")
        wait_for(lambda: self.sh.out(f"cat {HOME}/note.txt") == "first line\nsecond line", 20, 0.5,
                 "the text to be saved")
        self.shot("text-editor")
        self.facts["editor"] = view["id"]

    def test_file_chooser(self):
        """Ctrl+O in an app opens SplashOS's own file chooser, through the portal."""
        rc, out = self.as_user("busctl --user introspect org.freedesktop.portal.Desktop "
                               "/org/freedesktop/portal/desktop org.freedesktop.portal.FileChooser", timeout=60)
        assert "OpenFile" in out, f"the portal has no file chooser: {out}"
        if "editor" not in self.facts:
            raise Skip("no text editor")
        self.sh.run(f"su {USER} -c 'echo chosen > {HOME}/choose-me.txt'", check=True)
        before = {v["id"] for v in self.views()}
        self.qmp.keys("ctrl", "o")
        new = wait_for(lambda: next((v for v in self.views() if v["id"] not in before), None), 40, 1, "the file chooser")
        self.wait_text("files", "choose-me.txt")
        self.stable_screen(20)
        self.shot("file-chooser")
        assert self.sh.out(f"cat /proc/{new['pid']}/comm") == "splash-files", f"another chooser: {new}"
        self.qmp.keys("esc")
        wait_for(lambda: new["id"] not in {v["id"] for v in self.views()}, 20, 0.5, "Escape to close the chooser")
        self.close_all_views()

    def test_files_shows_the_home_folder(self):
        self.sh.run(f"su {USER} -c 'mkdir -p {HOME}/Folder-of-the-test'", check=True)
        self.as_user_bg("files", f"splash-files {HOME}")
        view = self.window("com.splashos.Files")
        self.shot("files")
        self.wait_text("files", "Folder-of-the-test")
        self.close_view(view)

    def test_calculator(self):
        self.as_user_bg("calculator", "splash-calculator")
        view = self.window("com.splashos.Calculator")
        self.qmp.type_text("12/4-1000\n")
        self.shot("calculator")
        # (a minus sign or a hyphen, with or without a separator)
        seen = [""]

        def answer():
            seen[0] = self.texts("alculator")
            return re.search(r"[-\u2212]997", seen[0])

        try:
            wait_for(answer, 20, 1, "the answer")
        except TimeoutError:
            raise AssertionError(f"12/4-1000: {seen[0][:500]!r}") from None
        self.close_view(view)

    def test_browser_runs_a_page(self):
        self.sh.run("mkdir -p /tmp/web", check=True)
        self.sh.write_file("/tmp/web/index.html", PAGE, "0644")
        self.sh.write_file("/tmp/web.py", GUEST_SERVER)
        self.sh.run("(cd /tmp/web && setsid -f python3 /tmp/web.py > /tmp/web.log 2>&1)", check=True)
        self.as_user_bg("surf", "surf-browser http://127.0.0.1:8000/")
        view = self.window("com.splashos.Surf", 90)
        wait_for(lambda: self.sh.ok("grep -q 'script-ran?42' /tmp/web/log"), 90, 1, "the page's script to run")
        self.stable_screen(30)
        self.shot("browser-welcome")
        self.qmp.keys("esc")  # the welcome of a new user lies over the page

        def page_shown():
            colors = list(self.qmp.screenshot()._samples())
            return sum(p[1] > p[0] + 30 for p in colors) > len(colors) / 4

        wait_for(page_shown, 30, 1, "the (green) page on the screen")
        self.shot("browser")
        self.close_view(view)

    def test_media_plays_a_sound(self):
        self.sh.run("su " + USER + " -c \"python3 - <<'X'\nimport wave,math,array\nw=wave.open('" + HOME + "/tone.wav','wb')\n"
                    "w.setnchannels(1);w.setsampwidth(2);w.setframerate(8000)\n"
                    "w.writeframes(array.array('h',(int(9000*math.sin(i/3)) for i in range(8000*240))).tobytes())\nX\"",
                    timeout=60, check=True)
        self.as_user_bg("media", f"splash-media {HOME}/tone.wav")
        view = self.window("com.splashos.Media")
        wait_for(lambda: "Stream/Output/Audio" in self.as_user("pw-dump", timeout=40)[1], 40, 1, "sound from Media")
        self.shot("media")
        self.close_view(view)

    TESTS = ["test_first_start", "test_login", "test_terminal_runs_a_command", "test_text_editor_saves",
             "test_file_chooser", "test_files_shows_the_home_folder", "test_calculator", "test_browser_runs_a_page",
             "test_media_plays_a_sound", "test_nothing_crashed", "test_nothing_waited_in_vain"]


SUITES = {"system": System, "apps": Apps, "work": Work}
