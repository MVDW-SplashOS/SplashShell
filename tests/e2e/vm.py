"""SplashOS e2e harness: boot the real image in QEMU and drive it.

Pure standard library (runs on the build VM's host Python, no pip).

- Vm        boots the SplashOS root filesystem with KVM, `snapshot=on`, so the
            image under test is never written to
- Qmp       QEMU monitor: screenshots, key presses, pointer
- Shell     a root shell on the guest's serial port (systemd debug shell),
            used to inspect the guest: processes, journal, Wayfire IPC
- Screen    a screenshot (PPM) with the few pixel statistics the tests use,
            savable as PNG
"""

from __future__ import annotations

import json
import os
import re
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import zlib
from pathlib import Path

# ---------------------------------------------------------------------------
# helpers


def kvm() -> bool:
    return os.access("/dev/kvm", os.R_OK | os.W_OK)


# Without KVM QEMU emulates the processor: everything takes many times as
# long, and so may every wait. Waits end as soon as there is what they wait for.
SLOW = float(os.environ.get("SPLASH_E2E_SLOW", 0)) or (1 if kvm() else 6)


def pause(seconds: float):
    """For what cannot be seen from outside: an animation, a focus change."""
    time.sleep(seconds * min(SLOW, 3))


def wait_for(predicate, timeout: float, interval: float = 0.5, what: str = "condition"):
    """Poll `predicate` until it returns something truthy; return that."""
    timeout *= SLOW
    deadline = time.monotonic() + timeout
    last = None
    while True:
        last = predicate()
        if last:
            return last
        if time.monotonic() >= deadline:
            raise TimeoutError(f"timed out after {timeout:.0f}s waiting for {what}")
        time.sleep(interval)


# ---------------------------------------------------------------------------
# QMP


class Qmp:
    def __init__(self, path: str, timeout: float = 30):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        wait_for(lambda: self._try_connect(path), timeout, 0.1, "QMP socket")
        self.sock.settimeout(30)
        self.buf = b""
        self._read()  # greeting
        self.execute("qmp_capabilities")

    def _try_connect(self, path):
        try:
            self.sock.connect(path)
            return True
        except OSError:
            return False

    def _read(self) -> dict:
        while b"\n" not in self.buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("QMP closed")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line)

    def execute(self, cmd: str, **args):
        msg = {"execute": cmd}
        if args:
            msg["arguments"] = args
        self.sock.sendall(json.dumps(msg).encode() + b"\n")
        while True:
            r = self._read()
            if "event" in r:
                continue
            if "error" in r:
                raise RuntimeError(f"QMP {cmd}: {r['error']}")
            return r.get("return")

    # ---- input ----------------------------------------------------------

    def keys(self, *combo: str, hold_ms: int = 80):
        """Press a key combination, e.g. keys('meta_l') or keys('ctrl', 'alt', 't')."""
        self.execute(
            "send-key",
            keys=[{"type": "qcode", "data": k} for k in combo],
            **{"hold-time": hold_ms},
        )
        # an emulated computer reads its keyboard slowly, and a full queue
        # drops keys: wait until this one has been pressed and released
        time.sleep(0.05 if SLOW == 1 else hold_ms / 1000 + 0.15)

    _CHARS = {" ": "spc", "-": "minus", ".": "dot", "/": "slash", "\n": "ret"}
    _SHIFTED = {">": "dot"}

    def type_text(self, text: str):
        for ch in text:
            if ch.isalpha() and ch.isupper():
                self.keys("shift", ch.lower())
            elif ch.isalnum():
                self.keys(ch)
            elif ch in self._CHARS:
                self.keys(self._CHARS[ch])
            elif ch in self._SHIFTED:
                self.keys("shift", self._SHIFTED[ch])
            else:
                raise ValueError(f"type_text: no qcode for {ch!r}")

    def click(self, x: int, y: int, width: int, height: int, button: str = "left"):
        """Absolute click (usb-tablet), screen coordinates in pixels."""
        ax = int(x * 0x7FFF / max(width - 1, 1))
        ay = int(y * 0x7FFF / max(height - 1, 1))
        self.execute(
            "input-send-event",
            events=[
                {"type": "abs", "data": {"axis": "x", "value": ax}},
                {"type": "abs", "data": {"axis": "y", "value": ay}},
            ],
        )
        if SLOW > 1:  # the pointer has to be seen there before the button
            time.sleep(0.4)
        for down in (True, False):
            self.execute(
                "input-send-event",
                events=[{"type": "btn", "data": {"down": down, "button": button}}],
            )
            time.sleep(0.05 if SLOW == 1 else 0.2)

    def move(self, x: int, y: int, width: int, height: int):
        """Move the pointer to (x, y) (usb-tablet, absolute)."""
        ax = int(x * 0x7FFF / max(width - 1, 1))
        ay = int(y * 0x7FFF / max(height - 1, 1))
        self.execute(
            "input-send-event",
            events=[
                {"type": "abs", "data": {"axis": "x", "value": ax}},
                {"type": "abs", "data": {"axis": "y", "value": ay}},
            ],
        )

    def scroll_with(self, key: str, x: int, y: int, width: int, height: int, direction: str = "down"):
        """One wheel step at (x, y) while `key` (a qcode, e.g. meta_l) is held."""
        self.execute("input-send-event", events=[{"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": key}}}])
        pause(0.1)
        try:
            self.scroll(x, y, width, height, direction)
            pause(0.1)
        finally:
            self.execute("input-send-event", events=[{"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": key}}}])
        pause(0.05)

    def scroll(self, x: int, y: int, width: int, height: int, direction: str = "down"):
        """One wheel step at (x, y): direction "up" or "down"."""
        ax = int(x * 0x7FFF / max(width - 1, 1))
        ay = int(y * 0x7FFF / max(height - 1, 1))
        self.execute(
            "input-send-event",
            events=[
                {"type": "abs", "data": {"axis": "x", "value": ax}},
                {"type": "abs", "data": {"axis": "y", "value": ay}},
            ],
        )
        for down in (True, False):
            self.execute(
                "input-send-event",
                events=[{"type": "btn", "data": {"down": down, "button": f"wheel-{direction}"}}],
            )
            time.sleep(0.05)

    # ---- screen ---------------------------------------------------------

    def screenshot(self) -> "Screen":
        fd, path = tempfile.mkstemp(suffix=".ppm")
        os.close(fd)
        try:
            self.execute("screendump", filename=path)
            return Screen.from_ppm(Path(path).read_bytes())
        finally:
            os.unlink(path)


# ---------------------------------------------------------------------------
# screenshots


class Screen:
    def __init__(self, width: int, height: int, rgb: bytes):
        self.width, self.height, self.rgb = width, height, rgb

    @classmethod
    def from_ppm(cls, data: bytes) -> "Screen":
        # P6 <w> <h> <max>\n<rgb>
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", data)
        if not m:
            raise ValueError("not a binary PPM")
        w, h = int(m.group(1)), int(m.group(2))
        return cls(w, h, data[m.end(): m.end() + w * h * 3])

    def pixel(self, x: int, y: int) -> tuple[int, int, int]:
        i = (y * self.width + x) * 3
        return self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]

    def _samples(self, x0=0, y0=0, x1=None, y1=None, step=4):
        x1 = self.width if x1 is None else x1
        y1 = self.height if y1 is None else y1
        for y in range(y0, y1, step):
            row = y * self.width
            for x in range(x0, x1, step):
                i = (row + x) * 3
                yield self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]

    @staticmethod
    def _lum(p) -> float:
        return 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]

    def lit_fraction(self, threshold: float = 20, **region) -> float:
        """Share of pixels brighter than `threshold` (0..255)."""
        n = lit = 0
        for p in self._samples(**region):
            n += 1
            lit += self._lum(p) > threshold
        return lit / max(n, 1)

    def mean_luminance(self, **region) -> float:
        vals = [self._lum(p) for p in self._samples(**region)]
        return sum(vals) / max(len(vals), 1)

    def distinct_colors(self, **region) -> int:
        return len(set(self._samples(**region)))

    def diff_fraction(self, other: "Screen", tolerance: int = 24) -> float:
        """Share of sampled pixels that changed by more than `tolerance`."""
        if (self.width, self.height) != (other.width, other.height):
            return 1.0
        n = changed = 0
        for a, b in zip(self._samples(), other._samples()):
            n += 1
            changed += max(abs(a[0] - b[0]), abs(a[1] - b[1]), abs(a[2] - b[2])) > tolerance
        return changed / max(n, 1)

    def save_png(self, path: Path):
        raw = b"".join(
            b"\x00" + self.rgb[y * self.width * 3:(y + 1) * self.width * 3]
            for y in range(self.height)
        )

        def chunk(kind: bytes, data: bytes) -> bytes:
            return (struct.pack(">I", len(data)) + kind + data
                    + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF))

        png = (b"\x89PNG\r\n\x1a\n"
               + chunk(b"IHDR", struct.pack(">IIBBBBB", self.width, self.height, 8, 2, 0, 0, 0))
               + chunk(b"IDAT", zlib.compress(raw, 6))
               + chunk(b"IEND", b""))
        path.write_bytes(png)


# ---------------------------------------------------------------------------
# guest root shell on the serial port


class Shell:
    """The systemd debug shell (root) on ttyS0.

    Commands are framed with a marker the echo can never match: the shell
    prints `@@<n+1000000>@@<rc>`, while an echoed command line would show
    the unexpanded `$((n+1000000))`.
    """

    def __init__(self, path: str, log: Path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        wait_for(lambda: self._try_connect(path), 30, 0.1, "serial socket")
        self.sock.setblocking(False)
        self.buf = b""
        self.n = 0
        self.log = log.open("ab")

    def _try_connect(self, path):
        try:
            self.sock.connect(path)
            return True
        except OSError:
            return False

    def _pump(self, timeout: float) -> bool:
        import select

        r, _, _ = select.select([self.sock], [], [], timeout)
        if not r:
            return False
        data = self.sock.recv(65536)
        if not data:
            raise ConnectionError("serial closed")
        self.log.write(data)
        self.log.flush()
        self.buf += data
        return True

    def _send(self, text: str):
        self.sock.setblocking(True)
        self.sock.sendall(text.encode())
        self.sock.setblocking(False)

    def wait_ready(self, timeout: float):
        """Wait for the debug shell, then make it a quiet scripting shell.

        Probe with a plain echo until the shell answers, and only then
        switch shells, exactly once: repeated `exec bash` lines queued up
        during boot would replace the shell again later and eat commands.
        """
        deadline = time.monotonic() + timeout * SLOW
        while True:
            self.n += 1
            token = f"ready{self.n + 1000000}"
            # the echo shows "ready$((..))" unexpanded; the output does not
            self._send(f"\necho ready$(({self.n}+1000000))\n")
            if self._expect(token.encode(), 3):
                break
            if time.monotonic() > deadline:
                raise TimeoutError("no debug shell on the serial port")
        # no readline (it would redraw our input), no echo, no prompt
        self._send("exec bash --noediting --norc --noprofile -i 2>&1\n")
        self._send("stty -echo -onlcr 2>/dev/null; PS1=''; PS2=''; export TERM=dumb\n")
        self.run("true", timeout=10)
        self.run("true", timeout=10)

    def resync(self, timeout: float = 30):
        """After a suspend: the port drops characters around the wake-up, so
        a line can arrive in pieces. Ctrl-C clears it; probe until an answer."""
        deadline = time.monotonic() + timeout
        while True:
            self.n += 1
            self._send(f"\x03\necho ready$(({self.n}+1000000))\n")
            if self._expect(f"ready{self.n + 1000000}".encode(), 2):
                return
            if time.monotonic() > deadline:
                raise TimeoutError("the serial shell did not come back after the suspend")

    def _expect(self, needle: bytes, timeout: float) -> bool:
        self.buf = b""
        deadline = time.monotonic() + timeout
        while needle not in self.buf:
            left = deadline - time.monotonic()
            if left <= 0:
                return False
            self._pump(min(left, 0.5))
        return True

    def run(self, cmd: str, timeout: float = 30, check: bool = False) -> tuple[int, str]:
        self.n += 1
        token = self.n + 1000000
        self.buf = b""
        self._send(f"{cmd}\n__rc=$?; echo; echo \"@@$(({self.n}+1000000))@@$__rc\"\n")
        pattern = re.compile(rb"@@" + str(token).encode() + rb"@@(\d+)")
        deadline = time.monotonic() + timeout * SLOW
        while True:
            m = pattern.search(self.buf)
            if m:
                out = self.buf[: m.start()].decode(errors="replace")
                rc = int(m.group(1))
                out = out.replace("\r", "")
                if out.endswith("\n"):
                    out = out[:-1]
                if check and rc != 0:
                    raise RuntimeError(f"guest command failed ({rc}): {cmd}\n{out}")
                return rc, out
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"guest command timed out: {cmd}")
            self._pump(min(left, 1.0))

    def out(self, cmd: str, timeout: float = 30) -> str:
        return self.run(cmd, timeout)[1].strip()

    def ok(self, cmd: str, timeout: float = 30) -> bool:
        return self.run(cmd, timeout)[0] == 0

    def write_file(self, path: str, content: str, mode: str = "0755"):
        delim = "SPLASH_E2E_EOF"
        assert delim not in content
        self.run(f"cat > {path} <<'{delim}'\n{content}\n{delim}\nchmod {mode} {path}", check=True)


# ---------------------------------------------------------------------------
# the VM


def default_kernel(disk: str) -> tuple[Path, Path] | None:
    """The kernel + initramfs to boot `disk` with.

    The image's own /boot (when the disk is mounted on the host) wins: its
    modules match it. The Splash Boot Manager's snapshot
    (install-test-entries.sh) goes stale whenever the kernel is rebuilt -
    booting it against newer modules hangs in the initramfs.
    """
    import subprocess

    mounts = subprocess.run(["findmnt", "-n", "-o", "TARGET", "-S", disk],
                            capture_output=True, text=True).stdout.split()
    for root in mounts:
        boot = Path(root) / "boot"
        kernels = sorted(boot.glob("vmlinuz-*"), key=lambda p: p.stat().st_mtime)
        initrds = sorted(boot.glob("initramfs-*.img"), key=lambda p: p.stat().st_mtime)
        if kernels and initrds:
            return kernels[-1], initrds[-1]
    base = Path("/mnt/bootmanager/splashos")
    if base.is_dir():
        versions = sorted(p for p in base.iterdir() if (p / "linux").exists())
        if versions:
            return versions[-1] / "linux", versions[-1] / "initrd"
    return None


def checkpoint_if_mounted(disk: str):
    """The VM reads the device directly. `sync` alone leaves recent writes
    in the ext4 journal, which the guest never replays (it booted stale
    files); a freeze checkpoints the journal, and flushing the device's
    buffers drops what an earlier VM run cached."""
    import subprocess
    import sys

    mounts = subprocess.run(["findmnt", "-n", "-o", "TARGET", "-S", disk],
                            capture_output=True, text=True).stdout.split()
    if not mounts:
        return
    print(f"note: {disk} is mounted on the host at {mounts[0]}; checkpointing it")
    subprocess.run(["sync"])
    if subprocess.run(["fsfreeze", "-f", mounts[0]]).returncode == 0:
        subprocess.run(["fsfreeze", "-u", mounts[0]])
    else:
        print("warning: could not freeze it; the guest may see stale files", file=sys.stderr)
    # QEMU reads the device through its page cache, and file data the host
    # wrote since an earlier run went around it: pages that run read are
    # stale (a rebuilt library came up as "invalid ELF header")
    subprocess.run(["blockdev", "--flushbufs", disk])


class Vm:
    # the SplashOS boot entry's cmdline, plus a root shell on the serial port.
    # The image is usually mounted (and being built) on the host, so the
    # device is never clean: start() checkpoints it first, fsck.mode=skip
    # and rootflags=noload keep the read-only guest from checking or
    # replaying a journal the host keeps writing. The guest only reads it
    # (snapshot=on).
    CMDLINE = (
        "root=/dev/vda ro rootflags=noload fsck.mode=skip systemd.volatile=overlay quiet loglevel=3 "
        "vt.global_cursor_default=0 splashos.bootlogo "
        "systemd.debug_shell=/dev/ttyS0"
    )

    def __init__(self, disk: str, kernel: Path, initrd: Path, workdir: Path,
                 memory: str = "4096", cpus: int = 4, width: int = 1280, height: int = 800,
                 extra_cmdline: str = "", share: Path | None = None,
                 data: Path | None = None, network: bool = False):
        # a squashfs (image.sh, or what mkupdate.sh publishes) cannot take
        # ext4's mount options
        self.squashfs = Path(disk).is_file() and Path(disk).open("rb").read(4) == b"hsqs"
        # a raw image that is written to: the splashos-data partition
        self.data = data
        # a network card with DHCP, but nothing behind it
        self.network = network
        self.disk, self.kernel, self.initrd = disk, kernel, initrd
        self.workdir = workdir
        self.memory, self.cpus = memory, cpus
        self.width, self.height = width, height
        self.extra_cmdline = extra_cmdline
        # host directory shared into the guest as 9p tag "splashe2e"
        self.share = share
        self.proc: subprocess.Popen | None = None
        self.qmp: Qmp | None = None
        self.shell: Shell | None = None
        self.boot_started = 0.0

    def start(self):
        checkpoint_if_mounted(self.disk)
        sockdir = Path(tempfile.mkdtemp(prefix="splash-e2e-"))
        self._sockdir = sockdir
        qmp_path, ser_path = str(sockdir / "qmp.sock"), str(sockdir / "ser.sock")
        cmdline = self.CMDLINE
        if self.squashfs:
            cmdline = cmdline.replace("rootflags=noload", "rootfstype=squashfs")
        cmd = [
            os.environ.get("QEMU", "qemu-system-x86_64"),
            # no PS/2 controller: the USB keyboard below is the only one, so
            # a key's press and release always reach the same device (with
            # both, a stuck Super turned clicks into Wayfire window moves)
            "-machine", "q35,i8042=off", *(["-accel", "kvm", "-cpu", "host"] if kvm() else
                                            ["-accel", "tcg,thread=multi,tb-size=1024", "-cpu", "max"]),
            "-m", self.memory, "-smp", str(self.cpus),
            "-kernel", str(self.kernel), "-initrd", str(self.initrd),
            "-append", f"{cmdline} {self.extra_cmdline}".strip(),
            # the image under test, never written to
            "-drive", f"file={self.disk},format=raw,if=virtio,snapshot=on,cache=unsafe",
            # SeaBIOS direct boot has no GOP -> virtio-vga for KMS. Behind a
            # PCIe root port with no-soft-reset, so the GPU keeps its state
            # over suspend (the Sleep tests): otherwise QEMU resets it on S3
            # and the display stays dark after wake-up.
            "-device", "pcie-root-port,id=gpu-port,chassis=1",
            "-device", f"virtio-vga,bus=gpu-port,xres={self.width},yres={self.height},"
                       "x-pcie-pm-no-soft-reset=on",
            "-display", "none",
            # USB input: QEMU's PS/2 keyboard also stops delivering keys
            # after suspend/resume (the Sleep tests)
            "-device", "qemu-xhci", "-device", "usb-tablet", "-device", "usb-kbd",
            # a sound card, so PipeWire has a sink for the volume tests
            "-audiodev", "none,id=snd0",
            "-device", "intel-hda", "-device", "hda-duplex,audiodev=snd0",
            *(["-netdev", "user,id=net0,restrict=on", "-device", "virtio-net-pci,netdev=net0,romfile="]
              if self.network else ["-nic", "none"]),
            "-chardev", f"socket,id=ser0,path={ser_path},server=on,wait=off",
            "-serial", "chardev:ser0",
            "-qmp", f"unix:{qmp_path},server=on,wait=off",
            "-monitor", "none",
        ]
        if self.data:
            cmd += ["-drive", f"file={self.data},format=raw,if=virtio,cache=unsafe"]
        if self.share:
            cmd += ["-virtfs", f"local,path={self.share},mount_tag=splashe2e,security_model=none,id=e2e"]
        self.workdir.mkdir(parents=True, exist_ok=True)
        (self.workdir / "qemu-cmdline.txt").write_text(" ".join(cmd) + "\n")
        self.qemu_log = (self.workdir / "qemu.log").open("wb")
        self.boot_started = time.monotonic()
        self.proc = subprocess.Popen(cmd, stdout=self.qemu_log, stderr=subprocess.STDOUT)
        time.sleep(0.5)
        if not self.alive():
            raise RuntimeError((self.workdir / "qemu.log").read_text().strip() or "qemu stopped")
        self.qmp = Qmp(qmp_path)
        self.shell = Shell(ser_path, self.workdir / "serial.log")

    def alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def stop(self):
        if self.qmp and self.alive():
            try:
                self.qmp.execute("quit")
            except Exception:
                pass
        if self.proc:
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        if getattr(self, "_sockdir", None):
            shutil.rmtree(self._sockdir, ignore_errors=True)

    def since_boot(self) -> float:
        return time.monotonic() - self.boot_started
