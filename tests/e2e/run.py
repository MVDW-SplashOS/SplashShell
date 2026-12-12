#!/usr/bin/env python3
"""End-to-end tests for the SplashOS desktop (login screen + shell).

Boots the real SplashOS image (kernel + initramfs + root filesystem) in
QEMU/KVM, read-only (`snapshot=on`), and walks it the way a user does - see
suite.py for the tests. Keyboard, pointer and screenshots go through QMP;
guest state (processes, journal, Wayfire IPC) is read from a root shell on
the serial port; fixtures (fake Wi-Fi/battery/backlight, a second account)
come in over a 9p share.

    sudo python3 -B tests/e2e/run.py               # /dev/vda3 + the BM snapshot
    sudo python3 -B tests/e2e/run.py --disk splashos.img --kernel K --initrd I
    sudo python3 -B tests/e2e/run.py -k wifi       # only tests matching
    tests/e2e/coverage.sh                          # the same, with line coverage

Root is needed to read the block device. Results, screenshots, the serial
log and the guest journal land in --out (default ./e2e-out).
Exit status: 0 all passed, 1 a test failed, 2 the harness could not start.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from suite import Skip, Suite, write_fixtures  # noqa: E402
from vm import Vm, default_kernel  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--disk", default="/dev/vda3", help="SplashOS root filesystem (block device or raw image)")
    ap.add_argument("--kernel", type=Path, help="kernel to boot (default: the mounted image's "
                    "/boot, else the boot manager's snapshot)")
    ap.add_argument("--initrd", type=Path, help="initramfs to boot (with --kernel)")
    ap.add_argument("--out", type=Path, default=Path("e2e-out"))
    ap.add_argument("-k", dest="pattern", help="only run tests whose name contains this "
                    "(the boot, wallpaper and login tests always run)")
    ap.add_argument("--memory", default="4096")
    ap.add_argument("--cpus", type=int, default=4)
    ap.add_argument("--coverage-dir", type=Path, help="coverage run (tests/e2e/coverage.sh): dir with "
                    "the instrumented splash-shell, shared into the guest; profiles land there")
    args = ap.parse_args()

    found = (args.kernel, args.initrd) if args.kernel and args.initrd else default_kernel(args.disk)
    if not found or not all(p.exists() for p in found):
        print("no kernel: pass --kernel and --initrd", file=sys.stderr)
        return 2
    kernel, initrd = found
    if not Path(args.disk).exists():
        print(f"no such disk: {args.disk}", file=sys.stderr)
        return 2

    args.out.mkdir(parents=True, exist_ok=True)
    for old in list(args.out.glob("*.png")) + list(args.out.glob("*.traceback.txt")):
        old.unlink()

    # shared with the guest: fixtures in, coverage profiles out
    share = (args.coverage_dir or args.out / "share").resolve()
    share.mkdir(parents=True, exist_ok=True)
    share.chmod(0o1777)
    write_fixtures(share)
    vm = Vm(args.disk, kernel, initrd, args.out, args.memory, args.cpus, share=share)
    print(f"booting {args.disk} with {kernel} ...")
    try:
        vm.start()
    except Exception as e:
        print(f"could not start the VM: {e}", file=sys.stderr)
        vm.stop()
        return 2

    suite = Suite(vm, args.out, coverage=bool(args.coverage_dir))
    results = []
    try:
        for name in Suite.TESTS:
            if args.pattern and args.pattern not in name and name not in Suite.PREREQUISITES:
                continue
            if not vm.alive():
                results.append((name, "FAIL", "the VM is gone (see qemu.log)", 0.0))
                print(f"FAIL  {name}: the VM is gone")
                continue
            t0 = time.monotonic()
            try:
                getattr(suite, name)()
                status, detail = "PASS", ""
            except Skip as e:
                status, detail = "SKIP", str(e)
            except Exception as e:
                status = "FAIL"
                detail = f"{type(e).__name__}: {e}"
                (args.out / f"{name}.traceback.txt").write_text(traceback.format_exc())
                try:
                    suite.shot(f"{name}-FAILED")
                except Exception:
                    pass
            dt = time.monotonic() - t0
            results.append((name, status, detail, dt))
            print(f"{status:4}  {name} ({dt:.1f}s){'  ' + detail if detail else ''}", flush=True)
        if vm.alive() and not suite.powered_off:
            suite.collect_guest_logs()
            suite.flush_coverage()
    finally:
        vm.stop()

    facts = {k: v for k, v in suite.facts.items() if isinstance(v, (int, float, str))}
    report = {"disk": args.disk, "kernel": str(kernel), "facts": facts,
              "results": [{"test": n, "status": s, "detail": d, "seconds": round(t, 1)}
                          for n, s, d, t in results]}
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n")

    failed = [r for r in results if r[1] == "FAIL"]
    passed = sum(r[1] == "PASS" for r in results)
    skipped = sum(r[1] == "SKIP" for r in results)
    print(f"\n{passed} passed, {len(failed)} failed, {skipped} skipped  -> {args.out}/")
    for k in ("login_screen_s", "login_to_desktop_s"):
        if k in facts:
            print(f"  {k}: {facts[k]}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
