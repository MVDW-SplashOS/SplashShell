#!/bin/bash
# Line coverage of splash-shell (desktop + login screen) under the e2e suite.
#
#   tests/e2e/coverage.sh [run.py args...]      (as your user; uses sudo)
#
# 1. builds splash-shell with -C instrument-coverage (+ the `coverage`
#    feature) inside the SplashOS image's chroot, with the image's own rustc
#    and libraries, plus the unit tests, which run right there
# 2. boots the image with the e2e suite; the instrumented binary is shared
#    into the guest (9p) and bind-mounted over /usr/bin/splash-shell, every
#    splash-shell process writes its profile back to the share
# 3. merges the profiles and reports with llvm-cov (rustup's llvm-tools,
#    same LLVM as the image's rustc)
#
# Environment: SPLASH_ROOT (image root, default /mnt/splashos), OUT (default
# ./e2e-out). Report: $OUT/coverage/index.html, summary on stdout.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
ROOT=${SPLASH_ROOT:-/mnt/splashos}
OUT=$(realpath -m "${OUT:-$REPO/e2e-out}")
COV=$OUT/cov            # shared with the guest: binary + *.profraw
STAGE=$OUT/cov-src      # vendored sources for the offline chroot build
CHROOT_SRC=/tmp/splash-cov-src

sysroot=$(rustc --print sysroot)
LLVM_BIN=$sysroot/lib/rustlib/x86_64-unknown-linux-gnu/bin
[ -x "$LLVM_BIN/llvm-cov" ] || { echo "llvm-cov missing: rustup component add llvm-tools" >&2; exit 2; }
[ -x "$ROOT/usr/bin/cargo" ] || { echo "no SplashOS image at $ROOT (SPLASH_ROOT)" >&2; exit 2; }

echo "== staging sources"
rm -rf "$STAGE"
sudo rm -rf "$COV"
mkdir -p "$STAGE" "$COV"
chmod 1777 "$COV"
cp -r "$REPO"/{Cargo.toml,Cargo.lock,src,data} "$STAGE/"
(cd "$STAGE" && cargo vendor --locked vendor > /dev/null)
mkdir -p "$STAGE/.cargo"
cat > "$STAGE/.cargo/config.toml" << 'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

echo "== instrumented build in $ROOT"
# only what this script mounted: a build session may share the chroot
mounted=()
cleanup() {
    for m in "${mounted[@]}"; do sudo umount "$m" 2>/dev/null || true; done
    mounted=()
    sudo rm -rf "$ROOT$CHROOT_SRC"
}
trap cleanup EXIT
sudo rm -rf "$ROOT$CHROOT_SRC"
sudo cp -r "$STAGE" "$ROOT$CHROOT_SRC"
if ! mountpoint -q "$ROOT/proc"; then sudo mount -t proc proc "$ROOT/proc"; mounted+=("$ROOT/proc"); fi
if ! mountpoint -q "$ROOT/dev"; then sudo mount --bind /dev "$ROOT/dev"; mounted+=("$ROOT/dev"); fi
sudo chroot "$ROOT" /bin/bash -euc "
    cd $CHROOT_SRC
    export CARGO_HOME=\$PWD/.cargo-home
    # coverage mapping points at the repo, so llvm-cov finds the sources
    export RUSTFLAGS='-C instrument-coverage --remap-path-prefix=$CHROOT_SRC=$REPO'
    cargo build --offline --features coverage
    # unit tests (pure logic, no display) - their profiles count too.
    # The first-frame test compares against splash-boot-screen's renders.
    mkdir -p prof refs
    export SPLASH_TEST_LOGO=/usr/share/splashos/boot-logo-static.raw
    for r in 1280x800 1920x1080 1024x768; do
        w=\${r%x*}; h=\${r#*x}
        truncate -s \$((w * h * 4)) refs/\$r.bin
        SPLASH_TEST_XRES=\$w SPLASH_TEST_YRES=\$h FB0=refs/\$r.bin SPLASH_TEST_PROGRESS=1 \
            LOGO=\$SPLASH_TEST_LOGO splash-boot-screen
        export SPLASH_TEST_REF_\$r=\$PWD/refs/\$r.bin
    done
    LLVM_PROFILE_FILE=\$PWD/prof/unit-%p.profraw cargo test --offline --features coverage
    cargo test --offline --features coverage --no-run --message-format=json \
        | sed -n 's/.*\"executable\":\"\([^\"]*\)\".*/\1/p' > test-binaries.txt
"
sudo install -m755 "$ROOT$CHROOT_SRC/target/debug/splash-shell" "$COV/splash-shell"
objects=(-object "$COV/splash-shell")
while read -r bin; do
    [ -n "$bin" ] || continue
    name=$(basename "$bin")
    sudo install -m755 "$ROOT$bin" "$COV/$name"
    objects+=(-object "$COV/$name")
done < <(sudo cat "$ROOT$CHROOT_SRC/test-binaries.txt")
sudo sh -c "cp $ROOT$CHROOT_SRC/prof/*.profraw '$COV/' 2>/dev/null || true"
cleanup
trap - EXIT

echo "== e2e run"
set +e
sudo python3 -B "$REPO/tests/e2e/run.py" --out "$OUT" --coverage-dir "$COV" "$@"
status=$?
set -e

echo "== coverage"
profiles=("$COV"/*.profraw)
[ -e "${profiles[0]}" ] || { echo "no profiles were written" >&2; exit 2; }
"$LLVM_BIN/llvm-profdata" merge -sparse "${profiles[@]}" -o "$OUT/splash-shell.profdata"
ignore='(/vendor/|/\.cargo|/rustc/|/\.rustup/)'
"$LLVM_BIN/llvm-cov" report "${objects[@]:1}" -instr-profile "$OUT/splash-shell.profdata" \
    -ignore-filename-regex "$ignore" | tee "$OUT/coverage.txt"
rm -rf "$OUT/coverage"
"$LLVM_BIN/llvm-cov" show "${objects[@]:1}" -instr-profile "$OUT/splash-shell.profdata" \
    -ignore-filename-regex "$ignore" -format html -show-line-counts-or-regions \
    -output-dir "$OUT/coverage" > /dev/null
"$LLVM_BIN/llvm-cov" export "${objects[@]:1}" -instr-profile "$OUT/splash-shell.profdata" \
    -ignore-filename-regex "$ignore" -format lcov > "$OUT/coverage.lcov"
echo "report: $OUT/coverage/index.html"
exit $status
