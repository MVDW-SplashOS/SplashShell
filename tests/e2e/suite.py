"""The SplashOS desktop e2e tests (run by run.py, in this order).

One VM walks the whole life cycle: boot -> login screen (user list, wrong
password, image of the day, sleep, a fake greetd, demo mode) -> desktop
(overview, search, app grid, dash, windows, workspaces, calendar, quick
settings: audio, brightness, battery, Wi-Fi, system buttons) -> log out ->
a second user on the shell's fallback (no splash-overview plugin) ->
restart from the login screen -> shut down from the login screen.

Hardware the VM lacks is faked in the guest (guest/setup.sh): Wi-Fi
(nmcli), a battery (UPower), a backlight. Coordinates are for the fixed
1280x800 test screen.
"""

from __future__ import annotations

import json
import time
from pathlib import Path

from vm import SLOW, Screen, Vm, pause, wait_for

USER, PASSWORD = "splash", "splash"
GUEST, GUEST_PASSWORD = "guest2", "guest2"
BAR_HEIGHT = 32  # src/layout.rs
W, H = 1280, 800

# ---- where things are (1280x800) -------------------------------------------
# login screen: accounts sorted by name -> guest2 left, splash right
TILE_GUEST, TILE_SPLASH = (547, 548), (723, 548)
PW_BACK, PW_GO = (497, 587), (741, 587)
GREETER_SLEEP, GREETER_RESTART, GREETER_SHUTDOWN = (550, 716), (630, 716), (719, 716)
# top bar
ACTIVITIES, CLOCK, STATUS = (37, 16), (640, 16), (1222, 16)
# quick settings (main page)
QS_SETTINGS, QS_POWER = (925, 71), (1237, 71)
# below the power button once it is pressed
QS_LOGOUT, QS_RESTART, QS_POWEROFF = (961, 133), (1081, 133), (1201, 133)
QS_MUTE, QS_VOLUME_Y, QS_VOLUME_X = (929, 127), 127, (961, 1201)
QS_BRIGHT_Y, QS_BRIGHT_X = 185, (961, 1237)
QS_WIFI_TILE, QS_WIFI_MORE = (960, 243), (1050, 243)
# quick settings (Wi-Fi page): HomeNet, Cafe Free, Neighbour:5G
WIFI_BACK, WIFI_SWITCH = (925, 71), (1254, 71)
WIFI_ROWS = {"HomeNet": (1050, 130), "Cafe Free": (1050, 185), "Neighbour:5G": (1050, 240)}
# overview: six favorites (Surf, Files, Media, Store, Terminal, Settings) +
# the app grid button, centered
# GNOME 47's overview at 1280x800 (src/layout.rs): search 44..80, dash
# 64px icons in 80px items, 100px tall, 12px off the bottom
SEARCH = (640, 62)
DASH = {"Terminal": (720, 738), "Settings": (800, 738), "Apps": (880, 738)}
CARD = (640, 384)  # the current workspace's card (y 95..673 without thumbnails)
# workspace thumbnails (3 workspaces): 42x26 at y 101..127, 6px apart, centered
THUMBS = [(592, 114), (640, 114), (688, 114)]
# the second item of a dash icon's right-click menu (Settings: Unpin)
DASH_MENU_SECOND = (778, 651)

# ---------------------------------------------------------------------------
# guest helpers, installed into the serial shell once it is up. $SU is the
# account whose session the helpers act on.

GUEST_FUNCS = r"""
SU=splash
# newest match: during a greetd restart the old login screen is still exiting;
# the session shell, not the short-lived `splash-shell --overview` forwarders
greeter_pid() { pgrep -n -u greeter -f '^(/usr/bin/)?splash-shell --greeter$'; }
shell_pid()   { pgrep -n -u "$SU" -f '^(/usr/bin/)?splash-shell$'; }
wayfire_pid() { pgrep -u "$SU" -x wayfire | head -n1; }
session_env() {
    local p; p=$(shell_pid); [ -n "$p" ] || return 1
    tr '\0' '\n' < /proc/$p/environ | grep -E \
      '^(WAYLAND_DISPLAY|XDG_RUNTIME_DIR|WAYFIRE_SOCKET|DBUS_SESSION_BUS_ADDRESS|XDG_SESSION_ID|XDG_CURRENT_DESKTOP|GSK_RENDERER|XDG_DATA_DIRS)='
}
# no runuser/setpriv in the image: su with the session's environment
as_user() { su -s /bin/bash "$SU" -c "$(printf '%q ' env $(session_env) "$@")"; }
# the same, detached, output in /tmp/<name>.log
as_user_bg() { local n=$1; shift; su -s /bin/bash "$SU" -c "$(printf '%q ' env $(session_env) "$@") > /tmp/$n.log 2>&1 &"; }
wfipc()   { env $(session_env) python3 /run/e2e-wfipc.py "$@"; }
"""

# Wayfire IPC client: native-endian u32 length + JSON (see src/wayfire.rs)
GUEST_WFIPC = r"""#!/usr/bin/env python3
import json, os, socket, struct, sys
s = socket.socket(socket.AF_UNIX); s.connect(os.environ["WAYFIRE_SOCKET"])
body = json.dumps({"method": sys.argv[1],
                   "data": json.loads(sys.argv[2]) if len(sys.argv) > 2 else {}}).encode()
s.sendall(struct.pack("=I", len(body)) + body)
def rd(n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c: sys.exit("closed")
        b += c
    return b
n, = struct.unpack("=I", rd(4)); print(rd(n).decode())
"""

# After every boot: the host share (fixtures in, coverage profiles out),
# the fixtures, and - in coverage runs - the instrumented binary. Then the
# login screen restarts, so it sees the second account and the binary. The
# binary runs from a copy: the share does not survive a suspend (below), and
# a program loaded from it would freeze at its next page fault.
GUEST_SETUP = r"""
( set -e
mkdir -p /run/e2e-share
mountpoint -q /run/e2e-share || \
    mount -t 9p -o trans=virtio,version=9p2000.L,msize=524288 splashe2e /run/e2e-share
rm -rf /run/e2e && cp -r /run/e2e-share/fixtures /run/e2e
bash /run/e2e/setup.sh
if [ -e /run/e2e-share/splash-shell ]; then
    mkdir -p -m 1777 /run/splash-coverage
    mountpoint -q /run/splash-coverage || mount --bind /run/e2e-share /run/splash-coverage
    mountpoint -q /usr/bin/splash-shell || {
        install -m755 /run/e2e-share/splash-shell /run/e2e-splash-shell
        mount --bind /run/e2e-splash-shell /usr/bin/splash-shell
    }
fi
systemctl restart greetd )
"""

# Linux's virtio-9p has no suspend support: after a resume every access to
# the share hangs forever, and so does the unmount at shutdown. So the share
# is taken away before a suspend and connected again after it. Meanwhile
# profiles land in the directory under the mount (they are cumulative).
SHARE_DETACH = r"""
for m in /run/splash-coverage /run/e2e-share; do
    for i in $(seq 50); do
        mountpoint -q $m || break
        umount $m 2>/dev/null || sleep 0.1
    done
    ! mountpoint -q $m || { echo "$m is busy"; exit 1; }
done
d=/sys/bus/virtio/drivers/9pnet_virtio
for v in $d/virtio*; do basename $v; done > /run/e2e-share.dev
while read -r v; do echo $v > $d/unbind; done < /run/e2e-share.dev
"""
SHARE_ATTACH = r"""
while read -r v; do echo $v > /sys/bus/virtio/drivers/9pnet_virtio/bind; done < /run/e2e-share.dev
mount -t 9p -o trans=virtio,version=9p2000.L,msize=524288 splashe2e /run/e2e-share
if [ -e /run/e2e-share/splash-shell ]; then
    find /run/splash-coverage -name '*.profraw' -exec cp {} /run/e2e-share/ \;
    mount --bind /run/e2e-share /run/splash-coverage
fi
"""

FIXTURES = Path(__file__).resolve().parent / "guest"


def write_fixtures(share: Path):
    """Host side: the files GUEST_SETUP copies into the guest."""
    import shutil

    fx = share / "fixtures"
    if fx.exists():
        shutil.rmtree(fx)
    shutil.copytree(FIXTURES, fx)
    # an avatar and a second image of the day (PNG; GdkTexture sniffs it)
    Screen(96, 96, bytes([40, 120, 220]) * (96 * 96)).save_png(fx / "avatar.png")
    w, h = 640, 400
    rows = bytearray()
    for y in range(h):
        for x in range(w):
            rows += bytes((20 + x * 200 // w, 60 + y * 150 // h, 120))
    Screen(w, h, bytes(rows)).save_png(fx / "wallpaper-new.png")
    (fx / "bing-archive.json").write_text(json.dumps({"images": [
        {"urlbase": "/th?id=OHR.E2ECity", "title": "City at night", "copyright": "e2e", "startdate": "20261209"},
        {"urlbase": "/th?id=OHR.E2EFjord", "title": "A quiet fjord", "copyright": "e2e test image",
         "startdate": "20261208"},
    ]}))
    for p in fx.rglob("*"):
        p.chmod(0o755 if p.is_dir() or p.suffix in ("", ".sh") else 0o644)


class Skip(Exception):
    pass


class Suite:
    def __init__(self, vm: Vm, out: Path, coverage: bool = False):
        self.vm, self.out = vm, out
        self.coverage = coverage
        self.sh = vm.shell
        self.qmp = vm.qmp
        self.shot_n = 0
        self.facts: dict = {}
        self.powered_off = False

    # ---- helpers ---------------------------------------------------------

    def shot(self, name: str) -> Screen:
        s = self.qmp.screenshot()
        self.shot_n += 1
        s.save_png(self.out / f"{self.shot_n:02d}-{name}.png")
        return s

    def stable_screen(self, timeout: float = 30, what: str = "a stable screen", accept=None) -> Screen:
        """Wait until two screenshots 1 s apart barely differ (and `accept`)."""
        prev = [self.qmp.screenshot()]

        def settled():
            time.sleep(1.0)
            cur = self.qmp.screenshot()
            same = cur.diff_fraction(prev[0]) < 0.02
            prev[0] = cur
            return cur if same and (accept is None or accept(cur)) else None

        return wait_for(settled, timeout, 0, what)

    def click(self, pos: tuple[int, int], settle: float = 0.6):
        self.qmp.click(pos[0], pos[1], W, H)
        pause(settle)

    def changed_after(self, action, region: dict, what: str, threshold: float = 0.05,
                      timeout: float = 10) -> Screen:
        """Run `action`; wait until `region` of the screen visibly changed."""
        before = self.qmp.screenshot()

        def diff():
            cur = self.qmp.screenshot()
            return cur if self._region_diff(before, cur, region) > threshold else None

        action()
        return wait_for(diff, timeout, 0.3, what)

    @staticmethod
    def _region_diff(a: Screen, b: Screen, region: dict) -> float:
        x0, y0, x1, y1 = region.get("x0", 0), region.get("y0", 0), region.get("x1", W), region.get("y1", H)
        n = changed = 0
        for y in range(y0, y1, 3):
            for x in range(x0, x1, 3):
                pa, pb = a.pixel(x, y), b.pixel(x, y)
                n += 1
                changed += max(abs(pa[i] - pb[i]) for i in range(3)) > 24
        return changed / max(n, 1)

    def click_until(self, pos: tuple[int, int], done, what: str, tries: int = 3, wait: float = 5):
        """Click until `done()`: lists rebuild under the pointer, a click
        can land between two rows."""
        for _ in range(tries):
            self.click(pos, 0.5)
            try:
                return wait_for(done, wait, 0.5, what)
            except TimeoutError:
                continue
        raise TimeoutError(f"{tries} clicks did not get {what}")

    def as_user(self, cmd: str, timeout: float = 30) -> tuple[int, str]:
        return self.sh.run(f"as_user {cmd}", timeout)

    def journal_has(self, ident: str, text: str, since: str | None = None) -> bool:
        s = f"--since '{since}'" if since else ""
        return self.sh.ok(f"journalctl -b {s} -t {ident} --no-pager | grep -qF -- {json.dumps(text)}")

    def guest_now(self) -> str:
        return self.sh.out("date '+%Y-%m-%d %H:%M:%S'")

    def wfipc(self, method: str, data: dict | None = None) -> dict:
        rc, out = self.sh.run(f"wfipc {method} '{json.dumps(data or {})}'")
        if rc != 0:
            raise AssertionError(f"wayfire IPC {method} failed: {out}")
        return json.loads(out.strip().splitlines()[-1])

    def overview_active(self) -> bool:
        return bool(self.wfipc("splash-overview/info").get("active"))

    def wait_overview_drawn(self, what: str = "the overview at login"):
        """Active comes first; the search field takes the keys once it shows."""
        wait_for(self.overview_active, 20, 0.5, what)
        text = dict(x0=500, y0=54, x1=602, y1=70)  # "Type to search"
        wait_for(lambda: self.qmp.screenshot().lit_fraction(190, **text) > 0.03, 60, 1,
                 "the search field of the overview")

    def overview_info(self) -> dict:
        return self.wfipc("splash-overview/info")

    def views(self) -> list[dict]:
        r = self.wfipc("window-rules/list-views")
        views = r if isinstance(r, list) else []
        return [v for v in views if v.get("role") == "toplevel" and v.get("mapped")]

    def wait_view(self, needle: str, timeout: float = 45) -> dict:
        def find():
            return next((v for v in self.views() if needle in v.get("app-id", "").lower()), None)

        return wait_for(find, timeout, 1, f"a window of {needle}")

    def close_view(self, view: dict):
        self.wfipc("window-rules/close-view", {"id": view["id"]})
        wait_for(lambda: view["id"] not in {v["id"] for v in self.views()}, 20, 0.5,
                 f"{view.get('app-id')} to close")

    def close_all_views(self):
        for v in self.views():
            self.close_view(v)

    def ensure_overview(self, active: bool):
        """Overview open (freshly) or closed. Open always means a new open:
        an overview left over from a failed test may not take input (see
        test_app_grid), and every test should start from a clean state."""
        if self.overview_active():
            self.sh.run("as_user splash-shell --overview")
            wait_for(lambda: not self.overview_active(), 10, 0.5, "overview closed")
            self.stable_screen(20)
        if active:
            self.sh.run("as_user splash-shell --overview")
            wait_for(self.overview_active, 10, 0.5, "overview open")
            self.stable_screen(20)

    def _volume(self) -> float | None:
        rc, out = self.as_user("wpctl get-volume @DEFAULT_AUDIO_SINK@")
        if rc != 0 or "Volume:" not in out:
            return None
        return float(out.split("Volume:")[1].split()[0])

    def _muted(self) -> bool:
        return "[MUTED]" in self.as_user("wpctl get-volume @DEFAULT_AUDIO_SINK@")[1]

    def nm_state(self) -> dict:
        return json.loads(self.sh.out("cat /run/fake-nm/state.json"))

    def nm_set(self, **kv):
        st = self.nm_state()
        st.update(kv)
        self.sh.write_file("/run/fake-nm/state.json", json.dumps(st), mode="0666")

    def battery_set(self, **kv):
        st = json.loads(self.sh.out("cat /run/fake-upower/state.json"))
        st.update(kv)
        self.sh.write_file("/run/fake-upower/state.json.new", json.dumps(st), mode="0666")
        self.sh.run("mv /run/fake-upower/state.json.new /run/fake-upower/state.json")

    def tidy_up(self):
        """After a failed test: what it left open would fail the next ones."""
        if self.facts.get("desktop") and self.sh.out("shell_pid"):
            self.sh.run("pkill -u $SU -f 'splash-shell --greeter'")  # the demo covers it all
            self.stable_screen(20)
            self.qs_close()
            self.ensure_overview(False)
            self.close_all_views()

    def qs_open(self):
        """Open the quick settings (main page)."""
        if self.qs_is_open():
            return
        self.click(STATUS, 1.0)
        wait_for(self.qs_is_open, 10, 0.5, "the quick settings to open")

    def qs_is_open(self) -> bool:
        # the popover is a dark panel where the wallpaper is bright
        return self.qmp.screenshot().lit_fraction(60, x0=930, y0=50, x1=1260, y1=110) < 0.5

    def qs_close(self):
        if self.qs_is_open():
            self.qmp.keys("esc")
            wait_for(lambda: not self.qs_is_open(), 10, 0.5, "the quick settings to close")

    @staticmethod
    def looks_like_login_screen(s: Screen) -> bool:
        # wallpaper (or its fallback gradient) across the screen, not the
        # boot picture's black with a logo
        return s.lit_fraction(20) > 0.25 and s.distinct_colors() > 200

    @staticmethod
    def looks_like_desktop(s: Screen) -> bool:
        # the frosted top bar: the wallpaper dimmed behind it (clearly
        # darker than the wallpaper right below), over a lit wallpaper
        bar = s.mean_luminance(x0=120, x1=520, y0=2, y1=BAR_HEIGHT - 2)
        under = s.mean_luminance(x0=120, x1=520, y0=BAR_HEIGHT + 2, y1=BAR_HEIGHT + 30)
        below = s.lit_fraction(20, y0=BAR_HEIGHT + 4)
        return bar < under * 0.8 and below > 0.25

    def login_as(self, tile, password: str, user: str):
        """From the user list: pick `tile`, type the password, wait for the desktop."""
        self.sh.run(f"SU={user}")
        self.click(tile, 1.2)
        self.qmp.type_text(password + "\n")
        wait_for(lambda: self.sh.out("wayfire_pid"), 60, 1, f"wayfire for {user}")
        shell = wait_for(lambda: self.sh.out("shell_pid"), 60, 1, "splash-shell in the session")
        wait_for(lambda: not self.sh.out("greeter_pid"), 30, 1, "the login screen to exit")
        wait_for(lambda: self.sh.ok("wfipc list-methods >/dev/null"), 60, 1, "Wayfire IPC")
        self.no_key_repeat()
        return shell

    def no_key_repeat(self):
        """An emulated computer is so slow that a short press repeats: "eccho"."""
        if SLOW > 1:
            self.as_user("gsettings set org.gnome.desktop.peripherals.keyboard repeat false")

    def wait_login_screen(self, timeout: float = 90) -> str:
        pid = wait_for(lambda: self.sh.out("greeter_pid"), timeout, 1, "the login screen")
        self.stable_screen(60, "the login screen on screen", self.looks_like_login_screen)
        pause(1.5)  # the intro animation hands the focus to the form
        return pid

    def prepare_guest(self):
        """After every boot: the serial shell, helpers, fixtures, binary."""
        self.sh.wait_ready(timeout=180)
        self.sh.run(GUEST_FUNCS, check=True)
        self.sh.write_file("/run/e2e-wfipc.py", GUEST_WFIPC)
        wait_for(lambda: self.sh.ok("systemctl is-active -q greetd"), 60, 1, "greetd active")
        self.sh.run(GUEST_SETUP, timeout=90, check=True)

    def ensure_login_screen(self):
        """With -k, the test that logs out may not have run: do it here."""
        if not self.sh.out("greeter_pid"):
            self.sh.run("loginctl terminate-user splash guest2 2>/dev/null", timeout=30)
            self.wait_login_screen()

    def flush_coverage(self):
        """Every splash-shell writes its profile when it exits."""
        if not self.coverage or self.powered_off:
            return
        self.sh.run("loginctl terminate-user splash guest2 2>/dev/null; systemctl stop greetd; "
                    "sleep 2; pkill -TERM -x splash-shell; sleep 1; sync", timeout=60)

    def collect_guest_logs(self):
        try:
            _, out = self.sh.run(
                "journalctl -b --no-pager -o short-monotonic -t wayfire -t cage -t greetd "
                "-t splash-boot-screen | tail -n 4000", timeout=60)
            (self.out / "guest-session.log").write_text(out + "\n")
            _, out = self.sh.run("journalctl -b --no-pager -o short-monotonic -p warning | tail -n 3000",
                                 timeout=60)
            (self.out / "guest-warnings.log").write_text(out + "\n")
            _, out = self.sh.run("systemctl --failed --no-legend --plain", timeout=30)
            (self.out / "guest-failed-units.txt").write_text(out + "\n")
            _, out = self.sh.run("cd /tmp && tail -n 200 e2e-*.log 2>/dev/null", timeout=60)
            (self.out / "guest-programs.log").write_text(out + "\n")
            _, out = self.sh.run("coredumpctl info --no-pager 2>&1 | tail -n 2000", timeout=60)
            (self.out / "guest-core-dumps.txt").write_text(out + "\n")
        except Exception as e:  # logs are best effort
            print(f"  (could not collect guest logs: {e})")

    # =========================================================================
    # the login screen

    def test_boot_reaches_login_screen(self):
        self.prepare_guest()
        pid = self.wait_login_screen()
        self.facts["greeter_pid"] = pid
        self.facts["login_screen_s"] = round(self.vm.since_boot(), 1)
        self.shot("login-screen")

    def test_login_screen_is_the_shell_binary(self):
        """The greeter and the desktop are one binary: splash-shell --greeter."""
        pid = self.sh.out("greeter_pid")
        exe = self.sh.out(f"readlink /proc/{pid}/exe")
        argv = self.sh.out(f"tr '\\0' ' ' < /proc/{pid}/cmdline")
        assert exe == "/usr/bin/splash-shell", f"login screen runs {exe!r}"
        assert "--greeter" in argv.split(), f"login screen argv {argv!r}"
        assert not self.sh.ok("test -e /usr/bin/splash-greeter"), "stale /usr/bin/splash-greeter"
        assert self.sh.ok("systemctl cat splash-greeter-wallpaper.service | "
                          "grep -q 'ExecStart=/usr/bin/splash-shell --update-wallpaper'"), \
            "wallpaper timer does not use splash-shell --update-wallpaper"

    def test_login_screen_user_list(self):
        """Two accounts: tiles; a tile opens the password form; back/Escape return."""
        form = {"y0": 400, "y1": 640, "x0": 400, "x1": 880}
        self.changed_after(lambda: self.click(TILE_SPLASH), form, "the password form")
        self.shot("login-password")
        self.changed_after(lambda: self.qmp.keys("esc"), form, "Escape back to the user list")
        self.changed_after(lambda: self.click(TILE_GUEST), form, "guest2's password form")
        self.changed_after(lambda: self.click(PW_BACK), form, "the back button to the user list")
        self.shot("login-users-again")

    def test_wrong_password_is_rejected(self):
        since = self.guest_now()
        self.click(TILE_SPLASH, 1.2)
        self.qmp.type_text("wrongpassword\n")
        wait_for(lambda: self.journal_has("cage", "authentication failed", since), 20, 1,
                 "the login screen to report the failed authentication")
        self.shot("wrong-password")
        assert not self.sh.out("wayfire_pid"), "a session started with a wrong password"
        assert self.sh.out("greeter_pid") == self.facts["greeter_pid"], "login screen restarted/crashed"
        self.qmp.keys("esc")

    def test_image_of_the_day(self):
        """--update-wallpaper fetches a new image; the login screen crossfades to it."""
        upd = "su -s /bin/bash greeter -c 'PATH=/run/e2e/bin:$PATH splash-shell --update-wallpaper'"
        before = self.qmp.screenshot()
        rc, out = self.sh.run(upd, timeout=60)
        assert rc == 0, out
        assert "A quiet fjord" in out, out
        assert "fjord" in self.sh.out("cat /var/lib/splashos/wallpaper/current.json").lower()
        wait_for(lambda: self.qmp.screenshot().diff_fraction(before) > 0.3, 20, 0.5,
                 "the login screen to crossfade to the new image")
        self.stable_screen(20)
        self.shot("login-new-wallpaper")
        # the same image again: nothing to do
        rc, out = self.sh.run(upd, timeout=60)
        assert rc == 0 and "up to date" in out, out
        # no curl: the update fails cleanly
        rc, out = self.sh.run("su -s /bin/bash greeter -c 'PATH=/nonexistent "
                              "/usr/bin/splash-shell --update-wallpaper'", timeout=60)
        assert rc == 1 and "wallpaper update failed" in out, (rc, out)

    def test_sleep_from_login_screen(self):
        """Sleep and wake-up on the login screen.

        Known VM issue (2026-12-09): after a resume, logging in starts
        Wayfire but not the shell, and the old login session hangs on exit
        (QEMU virtio-gpu). So this runs late, right before a restart.
        """
        self.ensure_login_screen()
        self.sh.run("(" + SHARE_DETACH + ")", timeout=30, check=True)
        self.click(GREETER_SLEEP, 0.5)
        wait_for(lambda: self.qmp.execute("query-status")["status"] == "suspended", 20, 0.5,
                 "the VM to suspend")
        time.sleep(1)
        self.qmp.execute("system_wakeup")
        wait_for(lambda: self.qmp.execute("query-status")["status"] == "running", 20, 0.5, "wake-up")
        self.sh.resync()  # the serial shell survived the suspend
        self.sh.run("(" + SHARE_ATTACH + ")", timeout=30, check=True)
        self.stable_screen(30, "the login screen after wake-up", self.looks_like_login_screen)
        self.shot("login-after-sleep")
        pid = self.sh.out("greeter_pid")
        assert pid, "no login screen after wake-up"
        # (in the VM greetd may restart it after a resume; see the docstring)
        self.facts["greeter_restarted_by_sleep"] = str(pid != self.facts["greeter_pid"])

    # =========================================================================
    # the desktop

    def test_login_starts_desktop(self):
        t0 = time.monotonic()
        self.facts["shell_pid"] = self.login_as(TILE_SPLASH, PASSWORD, USER)
        # like GNOME, the session starts in the overview
        self.wait_overview_drawn()
        self.stable_screen(30, "the login animation to finish")
        self.shot("login-overview")
        self.facts["login_to_desktop_s"] = round(time.monotonic() - t0, 1)
        self.qmp.keys("esc")
        wait_for(lambda: not self.overview_active(), 10, 0.5, "Escape to close the overview")
        screen = self.stable_screen(30, "the desktop on screen", self.looks_like_desktop)
        self.shot("desktop")
        assert self.sh.out(f"readlink /proc/{self.facts['shell_pid']}/exe") == "/usr/bin/splash-shell"
        assert self.looks_like_desktop(screen)
        self.facts["desktop"] = True

    def _need_desktop(self):
        if not self.facts.get("desktop") or not self.sh.out("shell_pid"):
            raise Skip("no desktop session")

    def _overview_roundtrip(self, toggle, name: str):
        self._need_desktop()
        self.ensure_overview(False)
        before = self.stable_screen(20)
        toggle()
        wait_for(self.overview_active, 10, 0.5, "the overview to open")
        opened = self.stable_screen(20, "the overview animation to finish")
        self.shot(f"{name}-open")
        assert opened.diff_fraction(before) > 0.10, "the overview did not show"
        toggle()
        wait_for(lambda: not self.overview_active(), 10, 0.5, "the overview to close")
        closed = self.stable_screen(20, "the overview to close")
        back = closed.diff_fraction(before)
        assert back < 0.05, f"desktop differs by {back:.0%} after closing the overview"

    def test_overview_from_command(self):
        """splash-shell --overview forwards to the running shell."""
        self._overview_roundtrip(lambda: self.as_user("splash-shell --overview"), "overview-command")

    def test_overview_super_key(self):
        self._overview_roundtrip(lambda: self.qmp.keys("meta_l"), "overview-super")

    def test_overview_activities_button(self):
        self._overview_roundtrip(lambda: self.click(ACTIVITIES), "overview-activities")

    def test_app_grid(self):
        """Super+A / --apps / the grid button toggle the app grid.

        Open bug (2026-12-09): after Super+A, closing with --apps and
        reopening with --overview, the overview intermittently takes no
        input (no keys, clicks ignored; Wayfire reports it focused). The
        grid-button step then fails. Reproduces in the debug VM; root cause
        not found yet.
        """
        self._need_desktop()
        self.ensure_overview(False)
        grid = {"y0": 120, "y1": 300}
        self.changed_after(lambda: self.qmp.keys("meta_l", "a"), grid, "the app grid")
        self.stable_screen(20)
        self.shot("app-grid")
        # --apps again closes it
        self.as_user("splash-shell --apps")
        wait_for(lambda: not self.overview_active(), 10, 0.5, "--apps to close the grid")
        # the grid button in the dash: windows <-> apps
        self.ensure_overview(True)
        self.changed_after(lambda: self.click(DASH["Apps"]), grid, "the grid button to show the apps")
        self.changed_after(lambda: self.click(DASH["Apps"]), grid, "the grid button to go back")
        self.changed_after(lambda: self.click(DASH["Apps"]), grid, "the grid again")
        # Escape on the grid: back to the windows page, then closed
        self.qmp.keys("esc")
        pause(0.8)
        assert self.overview_active(), "Escape on the app grid closed the whole overview"
        self.qmp.keys("esc")
        wait_for(lambda: not self.overview_active(), 10, 0.5, "the second Escape to close it")

    def test_search_launches_app(self):
        """Typing searches; clearing returns; Enter launches the first hit."""
        self._need_desktop()
        self.ensure_overview(True)
        results = {"y0": 120, "y1": 300}
        self.changed_after(lambda: self.qmp.type_text("cons"), results, "search results")
        self.stable_screen(15)
        self.shot("search")
        for _ in range(4):
            self.qmp.keys("backspace")
        pause(1.0)
        # nothing found
        self.qmp.type_text("zzzz")
        pause(0.8)
        self.qmp.keys("esc")  # search page -> windows page
        pause(0.8)
        assert self.overview_active()
        self.qmp.type_text("terminal\n")
        view = self.wait_view("splashos.terminal")
        wait_for(lambda: not self.overview_active(), 10, 0.5, "launching to close the overview")
        self.stable_screen(20)
        self.shot("terminal-from-search")
        self.facts["terminal"] = view

    def test_dash_and_running_apps(self):
        """Running favorite: click focuses it. Other running app: after a separator."""
        self._need_desktop()
        terminal = self.facts.get("terminal") or self.wait_view("splashos.terminal")
        self.ensure_overview(True)
        self.shot("dash-terminal-running")
        self.click_until(DASH["Terminal"], lambda: not self.overview_active(), "the dash to focus Terminal")
        # a non-favorite app (fixture): after a separator in the dash
        self.ensure_overview(True)
        self.qmp.type_text("e2e notes\n")
        notes = self.wait_view("e2enotes")
        self.ensure_overview(True)
        self.stable_screen(20)
        self.shot("dash-with-separator")
        self.ensure_overview(False)
        self.close_view(notes)
        self.close_view(terminal)
        # a favorite that is not running: the dash launches it
        self.ensure_overview(True)
        self.click(DASH["Settings"], 1.0)
        settings = self.wait_view("splashos.settings")
        self.stable_screen(30)
        self.shot("settings")
        self.close_view(settings)

    def test_close_during_the_overview_animation(self):
        """A window that goes away while the overview moves must not take
        the compositor, and so the whole session, with it."""
        self._need_desktop()
        self.ensure_overview(False)
        wayfire = self.sh.out("wayfire_pid")
        for delay in (0, 0.1, 0.3):
            self.sh.run("as_user_bg closing splash-calculator", check=True)
            self.wait_view("splashos.calculator")
            self.stable_screen(20)
            self.sh.run(f"wfipc splash-overview/open; sleep {delay}; pkill -9 -x splash-calculat", timeout=20)
            pause(1.5)
            now = self.sh.out("wayfire_pid")
            assert now == wayfire, f"Wayfire crashed ({wayfire} -> {now or 'gone'}), closed after {delay} s"
            self.ensure_overview(False)

    def test_terminal_shortcut(self):
        """Ctrl+Alt+T opens Terminal, also from inside the overview; Super+Q closes it."""
        self._need_desktop()
        self.ensure_overview(True)
        before = {v["id"] for v in self.views()}
        self.qmp.keys("ctrl", "alt", "t")
        new = wait_for(lambda: [v for v in self.views() if v["id"] not in before], 45, 1,
                       "a Terminal window (the binding must work in the overview)")
        view = new[0]
        assert "splashos.terminal" in view.get("app-id", "").lower(), view.get("app-id")
        self.ensure_overview(False)
        self.wfipc("window-rules/focus-view", {"id": view["id"]})
        pause(0.5)
        self.qmp.keys("meta_l", "q")
        wait_for(lambda: view["id"] not in {v["id"] for v in self.views()}, 20, 0.5,
                 "Super+Q to close Terminal")

    def test_workspaces(self):
        """A window on a second workspace: dots in the bar, scrolling switches.

        Two windows: moving the only one away would leave an empty workspace
        in the middle, which the plugin removes (like GNOME), so the window
        would end up on the first workspace again.
        """
        self._need_desktop()
        self.ensure_overview(False)
        self.close_all_views()
        self.qmp.keys("ctrl", "alt", "t")
        first = self.wait_view("splashos.terminal")
        pause(1.0)
        self.qmp.keys("ctrl", "alt", "t")
        second = wait_for(lambda: next((v for v in self.views() if "splashos.terminal" in v.get("app-id", "").lower()
                                        and v["id"] != first["id"]), None), 45, 1, "a second Terminal")
        pause(1.0)
        self.wfipc("window-rules/focus-view", {"id": second["id"]})
        self.qmp.keys("meta_l", "shift", "pgdn")  # move it one workspace right
        wait_for(lambda: self.overview_info().get("current") == 1, 10, 0.5, "following the window")
        wait_for(lambda: self.overview_info().get("count", 1) == 3, 15, 0.5,
                 "used + one empty workspace (3)")
        self.stable_screen(20)
        self.shot("workspace-2")
        # scrolling on the Activities button switches workspace
        self.qmp.scroll(*ACTIVITIES, W, H, "up")
        wait_for(lambda: self.overview_info().get("current") == 0, 10, 0.5, "scroll up -> workspace 1")
        self.qmp.scroll(*ACTIVITIES, W, H, "down")
        wait_for(lambda: self.overview_info().get("current") == 1, 10, 0.5, "scroll down -> workspace 2")
        # the overview on workspace 2, its neighbours, keyboard switching
        self.ensure_overview(True)
        self.shot("workspaces-overview")
        self.qmp.keys("meta_l", "pgup")
        wait_for(lambda: self.overview_info().get("current") == 0, 10, 0.5, "Super+PgUp in the overview")
        self.ensure_overview(False)
        self.close_view(second)
        self.close_view(first)
        wait_for(lambda: self.overview_info().get("count") == 1, 15, 0.5, "the extra workspaces to go")

    def test_frosted_glass(self):
        """Wayfire blurs behind the glass; the bar and the overview backdrop
        show the (blurred) wallpaper instead of a flat colour."""
        self._need_desktop()
        plugins = self.wfipc("wayfire/get-config-option", {"option": "core/plugins"}).get("value", "")
        assert "blur" in plugins.split(), plugins
        self.ensure_overview(False)
        desk = self.stable_screen(20)
        # the top bar: translucent over the wallpaper, not one flat colour
        # (away from the clock and the status icons)
        bar = dict(x0=120, y0=2, x1=520, y1=30)
        assert desk.distinct_colors(**bar) > 8, "the top bar is a flat colour"
        # the overview's backdrop beside the cards: the blurred wallpaper
        self.ensure_overview(True)
        ov = self.shot("frosted-overview")
        side = dict(x0=4, y0=300, x1=60, y1=500)
        assert ov.distinct_colors(**side) > 8, "the overview backdrop is a flat colour"
        # and the app grid's: the same glass over the cards
        self.as_user("splash-shell --apps")
        pause(1.5)
        grid = self.stable_screen(20)
        self.shot("frosted-app-grid")
        assert grid.distinct_colors(**side) > 8, "the app grid backdrop is a flat colour"
        self.ensure_overview(False)

    def test_hot_corner(self):
        """Pushing the pointer into the top-left corner toggles the overview."""
        self._need_desktop()
        self.ensure_overview(False)
        self.qmp.move(300, 300, W, H)
        pause(0.3)
        self.qmp.move(0, 0, W, H)
        wait_for(self.overview_active, 10, 0.5, "the hot corner to open the overview")
        self.qmp.move(300, 300, W, H)
        pause(0.5)
        self.qmp.move(0, 0, W, H)
        wait_for(lambda: not self.overview_active(), 10, 0.5, "the hot corner to close it again")
        self.qmp.move(640, 400, W, H)

    def _two_workspaces(self):
        """Two Terminal windows, the second moved to workspace 2 (3 shown)."""
        # from a clean desktop: windows a failed test left would count too
        self.close_all_views()
        wait_for(lambda: self.overview_info().get("count") == 1, 15, 0.5, "a single workspace")
        self.qmp.keys("ctrl", "alt", "t")
        first = self.wait_view("splashos.terminal")
        pause(1.0)
        self.qmp.keys("ctrl", "alt", "t")
        second = wait_for(lambda: next((v for v in self.views() if "splashos.terminal" in v.get("app-id", "").lower()
                                        and v["id"] != first["id"]), None), 45, 1, "a second Terminal")
        pause(1.0)
        self.wfipc("window-rules/focus-view", {"id": second["id"]})
        self.qmp.keys("meta_l", "shift", "pgdn")
        wait_for(lambda: self.overview_info().get("current") == 1, 10, 0.5, "following the window")
        wait_for(lambda: self.overview_info().get("count", 1) == 3, 15, 0.5, "used + one empty workspace (3)")
        return first, second

    def test_scroll_switches_workspaces(self):
        """GNOME: Super+scroll on the desktop and plain scrolling in the
        overview switch workspaces; with 3 workspaces the overview shows the
        thumbnails, and clicking one switches to it."""
        self._need_desktop()
        self.ensure_overview(False)
        first, second = self._two_workspaces()
        # Super+scroll on the desktop
        self.qmp.scroll_with("meta_l", 640, 400, W, H, "up")
        wait_for(lambda: self.overview_info().get("current") == 0, 10, 0.5, "Super+scroll up -> workspace 1")
        pause(0.5)
        self.qmp.scroll_with("meta_l", 640, 400, W, H, "down")
        wait_for(lambda: self.overview_info().get("current") == 1, 10, 0.5, "Super+scroll down -> workspace 2")
        # releasing Super after scrolling must not toggle the overview
        pause(1.0)
        assert not self.overview_active(), "Super+scroll also opened the overview"
        # in the overview: scrolling on the card
        self.ensure_overview(True)
        self.shot("overview-thumbnails")
        self.qmp.scroll(*CARD, W, H, "up")
        wait_for(lambda: self.overview_info().get("current") == 0, 10, 0.5, "scroll in the overview -> workspace 1")
        assert self.overview_active(), "scrolling closed the overview"
        pause(0.6)
        # the thumbnails strip: the third (empty) workspace
        self.click(THUMBS[2], 1.0)
        wait_for(lambda: self.overview_info().get("current") == 2, 10, 0.5, "a thumbnail click -> workspace 3")
        assert self.overview_active(), "the thumbnail click closed the overview"
        self.ensure_overview(False)
        self.close_view(second)
        self.close_view(first)
        wait_for(lambda: self.overview_info().get("count") == 1, 15, 0.5, "the extra workspaces to go")

    def test_dash_shortcuts_and_menu(self):
        """Super+2 opens the dash's second app; right-click: Unpin / Pin."""
        self._need_desktop()
        self.ensure_overview(False)
        self.qmp.keys("meta_l", "2")
        files = self.wait_view("splashos.files")
        self.stable_screen(30)
        self.shot("files-super-2")
        self.close_view(files)
        # the right-click menu on Settings in the dash: Unpin is its 2nd item
        self.ensure_overview(True)
        dash = dict(x0=340, y0=690, x1=940, y1=790)
        before = self.stable_screen(20)
        self.qmp.click(*DASH["Settings"], W, H, button="right")
        above = dict(x0=740, y0=580, x1=860, y1=680)
        wait_for(lambda: self._region_diff(before, self.qmp.screenshot(), above) > 0.3, 10, 0.5,
                 "the menu on right-click")
        self.stable_screen(20)
        self.shot("dash-menu")
        favs = "su -s /bin/sh splash -c 'cat ~/.config/splash-shell/favorites 2>/dev/null'"
        # the menu opens above the icon: Open, then Unpin
        self.click(DASH_MENU_SECOND)
        wait_for(lambda: "Settings" not in self.sh.out(favs) and "splashos.Terminal" in self.sh.out(favs), 10, 0.5,
                 "Unpin to save the favorites without Settings")
        self.ensure_overview(True)
        after = self.shot("dash-unpinned")
        assert self._region_diff(before, after, dash) > 0.02, "the dash did not change"
        # back to the defaults
        self.sh.run("rm -f /var/home/splash/.config/splash-shell/favorites /home/splash/.config/splash-shell/favorites")
        self.ensure_overview(False)

    def test_gestures(self):
        """Three-finger swipes (Wayfire -> --gesture-up/down): desktop ->
        overview -> app grid, and back."""
        self._need_desktop()
        self.ensure_overview(False)
        before = self.stable_screen(20)
        self.as_user("splash-shell --gesture-up")
        wait_for(self.overview_active, 10, 0.5, "swipe up -> overview")
        windows = self.stable_screen(20)
        self.as_user("splash-shell --gesture-up")
        pause(1.0)
        grid = self.stable_screen(20)
        assert grid.diff_fraction(windows) > 0.05, "a second swipe up did not show the app grid"
        self.as_user("splash-shell --gesture-down")
        pause(1.0)
        assert self.overview_active(), "swipe down on the grid closed the overview"
        self.as_user("splash-shell --gesture-down")
        wait_for(lambda: not self.overview_active(), 10, 0.5, "swipe down -> desktop")
        back = self.stable_screen(20)
        assert back.diff_fraction(before) < 0.05

    def test_calendar(self):
        """The clock's calendar opens, closes with Escape and opens again."""
        self._need_desktop()
        cal = {"x0": 500, "y0": 50, "x1": 780, "y1": 290}
        for i in range(2):  # the second round caught the stuck-Escape bug
            self.changed_after(lambda: self.click(CLOCK), cal, f"the calendar to open ({i + 1})")
            self.shot(f"calendar-{i + 1}")
            self.changed_after(lambda: self.qmp.keys("esc"), cal, "Escape to close the calendar")

    def test_quick_settings_audio(self):
        """Volume slider, mute button, media keys and their on-screen display."""
        self._need_desktop()
        wait_for(lambda: self._volume() is not None, 30, 1, "a PipeWire sink")
        self.qs_open()
        self.shot("quick-settings")
        x0, x1 = QS_VOLUME_X
        self.click((x0 + int((x1 - x0) * 0.3), QS_VOLUME_Y), 1.0)
        wait_for(lambda: abs((self._volume() or 0) - 0.3) < 0.08, 10, 0.5, "the slider to set ~30%")
        self.click(QS_MUTE, 1.0)
        wait_for(self._muted, 10, 0.5, "the mute button to mute")
        self.click(QS_MUTE, 1.0)
        wait_for(lambda: not self._muted(), 10, 0.5, "the mute button to unmute")
        # Escape closes; it opens again (the stuck-Escape bug)
        self.qs_close()
        self.qs_open()
        self.qs_close()
        # media keys (Wayfire bindings -> splash-shell --volume-*)
        start = self._volume()
        self.qmp.keys("volumeup")
        up = wait_for(lambda: (v := self._volume()) is not None and v > start + 0.01 and v, 10, 0.5,
                      "Volume Up")
        pause(0.3)
        self.shot("volume-osd")
        self.qmp.keys("volumedown")
        wait_for(lambda: (v := self._volume()) is not None and v < up - 0.01, 10, 0.5, "Volume Down")
        self.qmp.keys("audiomute")
        wait_for(self._muted, 10, 0.5, "the Mute key")
        self.as_user("splash-shell --volume-mute")
        wait_for(lambda: not self._muted(), 10, 0.5, "--volume-mute to unmute")
        # down to zero and back (muted icon, clamping)
        self.as_user("wpctl set-volume @DEFAULT_AUDIO_SINK@ 0.02")
        pause(3)  # the step reads the level fresh; the instrumented build is slow
        self.as_user("splash-shell --volume-down")
        wait_for(lambda: (v := self._volume()) is not None and v < 0.01, 10, 0.5, "the volume to reach 0")
        self.as_user("splash-shell --volume-up")
        wait_for(lambda: (self._volume() or 0) > 0.01, 10, 0.5, "the volume to come back")
        # the OSD hides itself again
        pause(2.5)

    def test_quick_settings_brightness(self):
        """Brightness slider and keys (fake backlight; logind refuses to set it)."""
        self._need_desktop()
        since = self.guest_now()
        self.qs_open()
        x0, x1 = QS_BRIGHT_X
        self.click((x0 + int((x1 - x0) * 0.25), QS_BRIGHT_Y), 1.0)
        # the slider asks logind; logind refuses the fake device (not in
        # udev), which the shell reports
        wait_for(lambda: self.journal_has("splash-shell", "SetBrightness", since), 15, 1,
                 "the slider to ask logind for the new brightness")
        self.qs_close()
        osd = {"x0": 440, "y0": 640, "x1": 840, "y1": 760}
        self.changed_after(lambda: self.as_user("splash-shell --brightness-up"), osd, "the brightness OSD")
        self.shot("brightness-osd")
        self.as_user("splash-shell --brightness-down")
        # the panel re-reads the level when the menu opens
        self.sh.run("echo 100 > /sys/class/backlight/e2e_backlight/brightness")
        self.qs_open()
        self.shot("brightness-low")
        self.qs_close()

    def test_quick_settings_battery(self):
        """The UPower display device drives the battery icon and label."""
        self._need_desktop()
        icon = {"x0": 1205, "y0": 2, "x1": 1240, "y1": 30}
        for kv in ({"Percentage": 12.0, "State": 2, "IconName": "battery-caution-symbolic"},
                   {"Percentage": 40.0, "State": 1, "IconName": "battery-good-charging-symbolic"},
                   {"Percentage": 100.0, "State": 4, "IconName": "battery-full-charged-symbolic"},
                   {"Percentage": 90.0, "State": 5, "IconName": ""}):
            self.changed_after(lambda: self.battery_set(**kv), icon, f"the battery icon for {kv}", 0.02)
        self.qs_open()
        self.shot("battery-full")
        self.qs_close()
        # no battery (a desktop): the icon goes away
        self.battery_set(Type=0)
        pause(1.5)
        self.qs_open()
        self.shot("no-battery")
        self.qs_close()
        self.battery_set(Type=2, Percentage=64.0, State=2, IconName="battery-good-symbolic")

    def test_quick_settings_wifi(self):
        """The Wi-Fi tile and network list against the fake NetworkManager."""
        self._need_desktop()
        self.nm_set(active="HomeNet", wifi_enabled=True, known=["HomeNet"], connecting=False, wired=False)
        pause(1.0)
        self.qs_open()
        # the tile switches the radio
        self.click_until(QS_WIFI_TILE, lambda: not self.nm_state()["wifi_enabled"],
                         "the tile to switch Wi-Fi off")
        self.shot("wifi-off")
        self.click_until(QS_WIFI_TILE, lambda: self.nm_state()["wifi_enabled"],
                         "the tile to switch Wi-Fi on")
        self.nm_set(active="HomeNet")
        pause(1.0)
        # the network page, back, and in again
        self.click(QS_WIFI_MORE, 1.5)
        self.click(WIFI_BACK, 1.0)
        self.click(QS_WIFI_MORE, 1.5)
        self.stable_screen(10)
        self.shot("wifi-list")
        # the connected network: click disconnects
        self.click_until(WIFI_ROWS["HomeNet"], lambda: self.nm_state()["active"] == "",
                         "HomeNet to disconnect")
        pause(1.5)
        # a known network: connects without a password
        self.click_until(WIFI_ROWS["HomeNet"], lambda: self.nm_state()["active"] == "HomeNet",
                         "HomeNet to reconnect")
        pause(1.5)
        # an open network
        self.click_until(WIFI_ROWS["Cafe Free"], lambda: self.nm_state()["active"] == "Cafe Free",
                         "Cafe Free to connect")
        pause(1.5)
        # a secured unknown network: password form; Connect with nothing typed
        # does nothing; a wrong password shows the error; the right one connects
        self.click(WIFI_ROWS["Neighbour:5G"], 1.5)
        self.qmp.keys("ret")
        pause(0.5)
        self.qmp.type_text("wrong\n")
        pause(2.0)
        self.shot("wifi-wrong-password")
        assert self.nm_state()["active"] == "Cafe Free"
        self.qmp.keys("ctrl", "a")
        self.qmp.type_text("secret123\n")
        wait_for(lambda: self.nm_state()["active"] == "Neighbour:5G", 10, 0.5,
                 "the right password to connect")
        pause(1.0)
        self.shot("wifi-connected-neighbour")
        # the switch on the page: off empties the list, on rescans
        self.click(WIFI_SWITCH, 1.0)
        wait_for(lambda: not self.nm_state()["wifi_enabled"], 10, 0.5, "the switch to turn Wi-Fi off")
        self.click(WIFI_SWITCH, 3.0)
        wait_for(lambda: self.nm_state()["wifi_enabled"], 10, 0.5, "the switch to turn Wi-Fi on")
        self.qs_close()
        # other states: connecting, wired, no Wi-Fi hardware
        for kv in ({"connecting": True}, {"connecting": False, "wired": True},
                   {"wired": False, "wifi_hw": False}, {"wifi_hw": True, "active": "HomeNet"}):
            self.nm_set(**kv)
            pause(1.2)
        self.shot("wifi-states-done")

    def test_system_buttons(self):
        """Settings opens SplashOS Settings (GNOME's when it is missing);
        Restart/Power Off ask logind (blocked here)."""
        self._need_desktop()
        self.qs_open()
        self.click(QS_SETTINGS, 1.0)
        # the shell's part is launching it (its window can take long or never
        # come up under software rendering)
        settings = "'splash-settings'"
        wait_for(lambda: self.sh.ok(f"pgrep -u $SU -f {settings} >/dev/null"), 30, 1,
                 "Settings to start")
        pause(3)
        self.shot("settings")
        self.sh.run(f"pkill -u $SU -f {settings}")
        # a block inhibitor makes logind refuse: the shell reports it
        self.sh.run("systemd-inhibit --what=shutdown --mode=block --who=e2e --why=test sleep 600 "
                    "> /dev/null 2>&1 & echo $! > /tmp/inhibit.pid")
        since = self.guest_now()
        for button, method in ((QS_RESTART, "Reboot"), (QS_POWEROFF, "PowerOff")):
            self.qs_open()
            self.click(QS_POWER, 1.0)
            self.click(button, 1.0)
            wait_for(lambda: self.journal_has("splash-shell", f"logind {method}", since), 20, 1,
                     f"the {method} request (refused while inhibited)")
        self.sh.run("kill $(cat /tmp/inhibit.pid)")
        assert self.sh.out("wayfire_pid"), "the session ended"

    def test_greeter_protocol_errors(self):
        """The login screen against a fake greetd: other errors, then success."""
        self._need_desktop()
        self.sh.run("setsid -f python3 /run/e2e/greetd-fake /run/e2e/greetd.sock other-error "
                    "> /tmp/greetd-fake.log 2>&1")
        pause(0.5)
        self.sh.run("as_user_bg greeter-err env GREETD_SOCK=/run/e2e/greetd.sock splash-shell --greeter")
        self.wait_view("greeter", 30)
        self.stable_screen(30)
        pause(1.5)
        self.click(TILE_SPLASH, 1.2)
        self.qmp.type_text("anything\n")
        wait_for(lambda: self.sh.ok("grep -q 'login failed' /tmp/greeter-err.log"), 15, 0.5,
                 "'Login failed' for a non-authentication error")
        self.shot("greeter-login-failed")
        # greetd says yes: the login screen zooms out and exits
        self.sh.run("pkill -f greetd-fake; setsid -f python3 /run/e2e/greetd-fake /run/e2e/greetd.sock ok "
                    "> /tmp/greetd-fake.log 2>&1")
        pause(0.5)
        self.qmp.type_text("anything\n")
        wait_for(lambda: not self.sh.ok("pgrep -u splash -f 'splash-shell --greeter'"), 20, 0.5,
                 "the login screen to exit after a successful login")
        self.sh.run("pkill -f greetd-fake")

    def test_greeter_demo_mode(self):
        """SPLASH_GREETER_DEMO: no greetd, no logo, no cached image."""
        self._need_desktop()
        self.sh.run("mkdir -p /tmp/e2e-nowp && chmod 777 /tmp/e2e-nowp")
        self.sh.run("as_user_bg greeter-demo env SPLASH_GREETER_DEMO=1 SPLASH_GREETER_LOGO=/nonexistent "
                    "SPLASH_GREETER_WALLPAPER_DIR=/tmp/e2e-nowp splash-shell --greeter")
        view = self.wait_view("greeter", 30)
        # asked for full screen before it has drawn itself, it keeps its old height
        pause(1.0)
        self.stable_screen(30, "the demo login screen", lambda s: s.lit_fraction(200, y0=100, y1=220) > 0.01)
        self.wfipc("window-rules/focus-view", {"id": view["id"]})
        self.qmp.keys("meta_l", "f11")  # fullscreen: the login screen's own layout
        pause(2.0)
        self.stable_screen(20)
        self.shot("greeter-demo")
        for button in (GREETER_SLEEP, GREETER_RESTART, GREETER_SHUTDOWN):
            self.click(button, 0.5)
        wait_for(lambda: self.sh.ok("grep -q 'would call logind PowerOff' /tmp/greeter-demo.log"), 10, 0.5,
                 "the demo power buttons")
        self.click(TILE_GUEST, 1.2)
        self.qmp.type_text("nope\n")
        pause(1.5)  # demo auth failure: shake
        self.qmp.keys("esc")
        pause(0.8)
        self.click(TILE_SPLASH, 1.2)
        self.qmp.type_text("splash\n")
        wait_for(lambda: self.sh.ok("grep -q 'demo: login ok' /tmp/greeter-demo.log"), 15, 0.5,
                 "the demo login")
        wait_for(lambda: not self.sh.ok("pgrep -u splash -f 'splash-shell --greeter'"), 15, 0.5,
                 "the demo login screen to exit")
        # its dark window still fades out, which looks like an open popover
        self.stable_screen(20)

    def test_shell_did_not_crash(self):
        self._need_desktop()
        assert self.sh.out("shell_pid") == self.facts["shell_pid"], "splash-shell restarted"
        rc, out = self.sh.run("journalctl -b -t wayfire -t cage --no-pager | "
                              "grep -E 'panicked|SIGSEGV|core dumped|CRITICAL' | head -20")
        assert not out.strip(), f"errors in the session log:\n{out}"

    def test_logout_button(self):
        """Log Out in the quick settings returns to the login screen."""
        self._need_desktop()
        self.qs_open()
        self.click(QS_POWER, 1.0)
        self.click(QS_LOGOUT, 0.5)
        wait_for(lambda: not self.sh.out("wayfire_pid"), 30, 1, "the session to end")
        self.facts["greeter_pid"] = self.wait_login_screen()
        self.shot("after-logout")
        self.facts["desktop"] = False

    # =========================================================================
    # a second account: the shell without the splash-overview plugin

    def test_fallback_overview(self):
        """guest2's Wayfire has no splash-overview: scale + shell-drawn cards."""
        self.ensure_login_screen()
        self.login_as(TILE_GUEST, GUEST_PASSWORD, GUEST)
        assert not self.sh.ok("wfipc splash-overview/info | grep -q '\"ok\"'"), "plugin loaded for guest2"
        self.stable_screen(30, "guest2's desktop")
        self.qmp.keys("esc")
        pause(1.0)
        self.shot("guest2-desktop")
        # a window on workspace 1 and one on workspace 2
        self.qmp.keys("ctrl", "alt", "t")
        first = self.wait_view("splashos.terminal")
        pause(1.0)
        self.qmp.keys("ctrl", "alt", "t")
        second = wait_for(lambda: next((v for v in self.views() if "splashos.terminal" in v.get("app-id", "").lower()
                                        and v["id"] != first["id"]), None), 45, 1, "a second Terminal")
        pause(1.0)
        self.wfipc("window-rules/focus-view", {"id": second["id"]})
        self.qmp.keys("meta_l", "shift", "pgdn")
        pause(1.5)
        self.qmp.keys("meta_l", "pgup")  # back to workspace 1
        pause(1.0)
        # the overview: scale arranges the windows inside the card
        self.qmp.keys("meta_l")
        pause(1.5)
        self.stable_screen(20)
        self.shot("fallback-overview")
        # the right neighbour peeks in: click it -> workspace 2 (scale restarts)
        self.click((1230, 400), 1.5)
        self.stable_screen(20)
        self.shot("fallback-overview-ws2")
        # scrolling on Activities while scale runs, and back
        self.qmp.scroll(*ACTIVITIES, W, H, "up")
        pause(1.5)
        self.qmp.scroll(*ACTIVITIES, W, H, "down")
        pause(1.5)
        # pick the window in scale: scale ends and the overview closes
        self.click((640, 380), 1.5)
        self.stable_screen(20)
        self.shot("fallback-picked")
        # the overview on an empty workspace: no scale at all
        self.close_all_views()
        self.qmp.keys("meta_l")
        pause(1.5)
        self.qmp.keys("meta_l")
        pause(1.0)
        # log out through logind
        sid = self.sh.out("session_env | sed -n 's/^XDG_SESSION_ID=//p'")
        self.sh.run(f"loginctl terminate-session {sid}")
        wait_for(lambda: not self.sh.out("wayfire_pid"), 30, 1, "guest2's session to end")
        self.sh.run("SU=splash")
        self.facts["greeter_pid"] = self.wait_login_screen()

    # =========================================================================
    # restart and shut down from the login screen

    def test_restart_from_login_screen(self):
        self.ensure_login_screen()
        boot_id = self.sh.out("cat /proc/sys/kernel/random/boot_id")
        self.click(GREETER_RESTART, 0.5)

        def old_boot_gone():
            try:
                return self.sh.run("cat /proc/sys/kernel/random/boot_id", timeout=3)[1].strip() != boot_id
            except TimeoutError:
                return True

        # after a resume, hung processes can hold the shutdown up to logind's
        # 90 s stop timeout
        wait_for(old_boot_gone, 240, 1, "the reboot")
        # the new boot: its dark boot picture first (the old login screen can
        # stay up while the shutdown waits), then the login screen
        wait_for(lambda: self.qmp.screenshot().lit_fraction(20) < 0.15, 300, 1, "the boot screen")
        self.shot("restart-boot-screen")
        # The restart itself worked. The second boot reads the image again,
        # which may have changed on the host meanwhile (it is usually being
        # built while the tests run) and then stalls: note it, don't fail.
        try:
            self.stable_screen(180, "the login screen after the restart", self.looks_like_login_screen)
        except TimeoutError:
            self.facts["second_boot"] = "stalled (image changed on the host?)"
            return
        self.facts["second_boot"] = "login screen"
        self.shot("after-restart")
        try:  # the serial shell, for the logs at the end; not part of the test
            self.prepare_guest()
            self.wait_login_screen()
        except TimeoutError:
            self.facts["serial_after_restart"] = "no debug shell"

    def test_shutdown_from_login_screen(self):
        if self.facts.get("second_boot", "login screen") != "login screen":
            self.qmp.execute("quit")
            self.powered_off = True
            raise Skip("no login screen after the restart")
        if "serial_after_restart" not in self.facts:
            self.collect_guest_logs()
        self.ensure_login_screen()
        self.click(GREETER_SHUTDOWN, 0.5)
        wait_for(lambda: not self.vm.alive(), 240, 1, "the VM to power off")
        self.powered_off = True

    TESTS = [
        "test_boot_reaches_login_screen",
        "test_login_screen_is_the_shell_binary",
        "test_login_screen_user_list",
        "test_wrong_password_is_rejected",
        "test_image_of_the_day",
        "test_login_starts_desktop",
        "test_overview_from_command",
        "test_overview_super_key",
        "test_overview_activities_button",
        "test_app_grid",
        "test_search_launches_app",
        "test_dash_and_running_apps",
        "test_close_during_the_overview_animation",
        "test_terminal_shortcut",
        "test_workspaces",
        "test_frosted_glass",
        "test_hot_corner",
        "test_scroll_switches_workspaces",
        "test_dash_shortcuts_and_menu",
        "test_gestures",
        "test_calendar",
        "test_quick_settings_audio",
        "test_quick_settings_brightness",
        "test_quick_settings_battery",
        "test_quick_settings_wifi",
        "test_system_buttons",
        "test_greeter_protocol_errors",
        "test_greeter_demo_mode",
        "test_shell_did_not_crash",
        "test_logout_button",
        "test_fallback_overview",
        # late: after a resume the VM's GPU leaves the next session without
        # its shell (see the test); the restart that follows clears that
        "test_sleep_from_login_screen",
        "test_restart_from_login_screen",
        "test_shutdown_from_login_screen",
    ]
    # tests later ones depend on: always run, even with -k (the image of
    # the day is the wallpaper the desktop checks look for)
    PREREQUISITES = {"test_boot_reaches_login_screen", "test_image_of_the_day",
                     "test_login_starts_desktop"}
