#!/bin/sh
# The tests that need a display, each in a process of its own on a virtual
# screen, at the same time. With COVERAGE=1: line coverage of the crate, unit
# tests included (needs cargo-llvm-cov and the llvm-tools of rustup).
# SPLASH_SHOTS=<folder> keeps pictures.
set -e
cd "$(dirname "$0")/.."
export GDK_BACKEND=x11 GTK_A11Y=none GSETTINGS_BACKEND=memory GSK_RENDERER=cairo
unset WAYLAND_DISPLAY DISPLAY
test="cargo test"
if [ -n "$COVERAGE" ]; then
    cargo llvm-cov clean --workspace
    test="cargo llvm-cov --no-report test"
fi
status=0
$test || status=1
pids=""
for name in scripted_icon folders_by_hand on_the_desktop folders_in_the_overview arriving_in_the_overview files_in_the_overview; do
    dbus-run-session --config-file=tests/bus.conf -- xvfb-run -a -s "-screen 0 1280x800x24" $test "$name" -- --ignored &
    pids="$pids $!"
done
for pid in $pids; do wait "$pid" || status=1; done
[ -z "$COVERAGE" ] || cargo llvm-cov report "$@"
exit $status
