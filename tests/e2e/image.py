#!/usr/bin/env python3
"""A bootable image of a SplashOS root, for the end-to-end tests.

    tests/e2e/image.py --out DIR [--root /] [--builder ~/SplashOS/SplashBuilder]
                       [--with FILE=/usr/bin/splash-files ...]

Writes DIR/root.sqfs, DIR/initramfs.img, DIR/vmlinuz and DIR/image.json. It is
what mkupdate.sh would publish of that root (the same files are left out), with
these differences:

  * the password of `splash` is `splash`, and no other account has one;
  * /var is empty: the data disk of the VM is seeded from the image's factory
    copy, as on the first start of a new computer. Nothing of the /var (and
    /home) of this computer is in the image;
  * what belongs to one computer stays out: machine-id, host keys, saved
    networks, automatic login;
  * --with puts a new build of a program in it: a change is tested in the whole
    system before it is installed.

Works on the running system and without root. The few files only root can read
are then empty in the image; image.json names them, and the tests allow for
what needs them (printing). With root nothing is missing.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

LEFT_OUT = """proc/* sys/* dev/* run/* tmp/* var/* efi/* root/* media/* mnt/* lost+found .build_* usr/src/*
boot/initramfs-* etc/machine-id etc/ssh/ssh_host_* etc/NetworkManager/system-connections/* etc/.pwd.lock
etc/shadow* etc/gshadow* etc/greetd/config.toml""".split()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--root", type=Path, default=Path("/"))
    ap.add_argument("--builder", type=Path, default=Path.home() / "SplashOS/SplashBuilder",
                    help="a SplashBuilder checkout: its list of what an image leaves out")
    ap.add_argument("--with", dest="extra", action="append", default=[], metavar="FILE=PATH")
    args = ap.parse_args()
    root, out = args.root.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="splash-image-"))
    try:
        return build(args, root, out, work)
    finally:
        shutil.rmtree(work, ignore_errors=True)


def build(args, root: Path, out: Path, work: Path) -> int:
    utils = args.builder / "SplashBuilder"
    skip = work / "exclude"
    if (utils / "utils/image_excludes.py").exists():
        subprocess.run([sys.executable, utils / "utils/image_excludes.py", root, utils / "build-only.txt",
                        work / "list", "--wildcards", skip], check=True)
    else:
        print(f"note: no SplashBuilder at {args.builder}: the compilers stay in the image", file=sys.stderr)
    replaced = {}
    for e in args.extra:
        file, _, path = e.partition("=")
        if not path.startswith("/") or not Path(file).is_file():
            print(f"--with {e}: expected FILE=/PATH/IN/THE/IMAGE", file=sys.stderr)
            return 2
        replaced[path] = Path(file).resolve()
    with skip.open("a") as f:
        f.write("\n".join(LEFT_OUT + [p[1:] for p in replaced]) + "\n")

    # the accounts of the image, with the password of the tests
    hashed = subprocess.run(["openssl", "passwd", "-6", "splash"], capture_output=True, text=True, check=True).stdout.strip()
    names = [line.split(":")[0] for line in (root / "etc/passwd").read_text().splitlines()]
    (work / "shadow").write_text("".join(f"{n}:{hashed if n == 'splash' else '*'}:20000:0:99999:7:::\n" for n in names))
    groups = [line.split(":") for line in (root / "etc/group").read_text().splitlines()]
    (work / "gshadow").write_text("".join(f"{g[0]}:!::{g[3]}\n" for g in groups))
    # (Settings writes automatic login there: [initial_session])
    greetd = (root / "etc/greetd/config.toml").read_text()
    (work / "greetd").write_text(re.sub(r"(?ms)^\[initial_session\].*?(?=^\[|\Z)", "", greetd))
    pseudo = [f'/etc/shadow f 640 0 0 cat "{work}/shadow"', f'/etc/gshadow f 640 0 0 cat "{work}/gshadow"',
              f'/etc/greetd/config.toml f 644 0 0 cat "{work}/greetd"', "/etc/machine-id f 444 0 0 true"]
    for path, file in replaced.items():
        pseudo.append(f'{path} f {0o755 if os.access(file, os.X_OK) else 0o644:o} 0 0 cat "{file}"')
    (work / "pseudo").write_text("\n".join(pseudo) + "\n")

    image = out / "root.sqfs"
    # half of the processors: the computer may be in use
    r = subprocess.run(["mksquashfs", root, image, "-wildcards", "-ef", skip, "-pf", work / "pseudo", "-comp", "zstd",
                        "-Xcompression-level", "3", "-processors", str(max(1, (os.cpu_count() or 2) // 2)),
                        "-no-progress", "-noappend"], capture_output=True, text=True)
    if r.returncode:
        print(r.stderr[-2000:], file=sys.stderr)
        return 1
    prefix = str(root).rstrip("/")
    unreadable = sorted({"/" + m.removeprefix(prefix).lstrip("/")
                         for m in re.findall(r"Failed to read file (.*), creating empty file", r.stdout + r.stderr)})

    kernels = sorted((root / "boot").glob("vmlinuz-*"), key=lambda p: p.stat().st_mtime)
    if not kernels:
        print(f"no kernel in {root}/boot", file=sys.stderr)
        return 1
    shutil.copyfile(kernels[-1], out / "vmlinuz")
    version = re.match(r"vmlinuz-([\d.]+)", kernels[-1].name)[1]
    own = root / f"boot/initramfs-{version}.img"
    if os.access(own, os.R_OK):
        shutil.copyfile(own, out / "initramfs.img")
        initramfs = "the image's own"
    elif root == Path("/"):
        # only root may read it: the same dracut makes the same thing again
        # (a clean PATH, or what is in it ends up in the initramfs)
        env = {"PATH": "/usr/sbin:/usr/bin", "HOME": str(work), "LC_ALL": "C"}
        r = subprocess.run(["dracut", "--force", "--no-hostonly", "--kver", version, "--tmpdir", work,
                            out / "initramfs.img"], env=env, capture_output=True, text=True)
        if r.returncode:
            print(r.stdout[-2000:] + r.stderr[-2000:], file=sys.stderr)
            return 1
        initramfs = "made again with dracut"
    else:
        print(f"cannot read {own}", file=sys.stderr)
        return 1
    os.chmod(out / "initramfs.img", 0o644)

    release = dict(re.findall(r'^(\w+)="?([^"\n]*)', (root / "etc/os-release").read_text(), re.M))
    (out / "image.json").write_text(json.dumps({
        "version": release.get("IMAGE_VERSION"), "kernel": version, "initramfs": initramfs,
        "unreadable": unreadable, "with": {p: str(f) for p, f in replaced.items()}}, indent=2) + "\n")
    print(f"{image}: {image.stat().st_size / 1e9:.1f} GB, SplashOS {release.get('IMAGE_VERSION')}, "
          f"{len(unreadable)} files only root can read")
    return 0


if __name__ == "__main__":
    sys.exit(main())
