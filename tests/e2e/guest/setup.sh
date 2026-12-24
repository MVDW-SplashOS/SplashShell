#!/bin/bash
# e2e fixtures, run as root in the booted guest before the login screen is
# (re)started. Everything lands in the volatile overlay: gone on reboot.
#   - fake nmcli (Wi-Fi networks, password prompts) and fake UPower
#     (a laptop battery): hardware the test VM does not have
#   - a fake backlight under /sys/class/backlight
#   - a second account, so the login screen shows its user list, and an
#     AccountsService picture for the main user
#   - a fake curl for `splash-shell --update-wallpaper` (no network)
set -eu
E2E=/run/e2e

# ---- Wi-Fi ---------------------------------------------------------------
[ -e /usr/bin/nmcli.real ] || mv /usr/bin/nmcli /usr/bin/nmcli.real
install -m755 $E2E/nmcli /usr/bin/nmcli
rm -rf /run/fake-nm
nmcli -t -f WIFI general > /dev/null   # creates the shared state as root

# ---- battery ----------------------------------------------------------------
systemctl stop upower.service 2>/dev/null || true
systemctl mask --runtime upower.service >/dev/null 2>&1 || true
pkill -f upower-fake 2>/dev/null || true
setsid -f python3 $E2E/upower-fake > /run/upower-fake.log 2>&1
for _ in $(seq 600); do grep -q ready /run/upower-fake.log && break; sleep 0.1; done
grep -q ready /run/upower-fake.log

# ---- backlight --------------------------------------------------------------
if ! mountpoint -q /sys/class/backlight; then
    mount -t tmpfs -o mode=0755 e2e-backlight /sys/class/backlight
fi
mkdir -p /sys/class/backlight/e2e_backlight
echo raw > /sys/class/backlight/e2e_backlight/type
echo 1000 > /sys/class/backlight/e2e_backlight/max_brightness
echo 600 > /sys/class/backlight/e2e_backlight/brightness
chmod 666 /sys/class/backlight/e2e_backlight/brightness

# ---- accounts ---------------------------------------------------------------
id guest2 >/dev/null 2>&1 || useradd -m -c "Guest Tester" -s /bin/bash guest2
echo guest2:guest2 | chpasswd
# guest2's desktop runs without the splash-overview plugin: the shell's
# fallback (Wayfire's scale + cards drawn by the shell)
install -d -o guest2 -g guest2 /home/guest2/.config
sed -e 's/^  vswitch \\$/  vswitch/' -e '/^  splash-overview$/d' -e '/^\[splash-overview\]/,$d' \
    /usr/share/splashos/wayfire.ini \
    > /home/guest2/.config/wayfire.ini
chown guest2:guest2 /home/guest2/.config/wayfire.ini
mkdir -p /var/lib/AccountsService/icons
install -m644 $E2E/avatar.png /var/lib/AccountsService/icons/splash

# ---- a non-favorite app ---------------------------------------------------------
install -D -m644 $E2E/org.splashos.E2ENotes.desktop \
    /usr/local/share/applications/org.splashos.E2ENotes.desktop

# ---- wallpaper download -------------------------------------------------------
mkdir -p $E2E/bin
cat > $E2E/bin/curl << 'EOF'
#!/bin/sh
# fake curl: the Bing archive and its image from /run/e2e
for a; do [ "$prev" = -o ] && out=$a; prev=$a; done
case "$a" in
    *HPImageArchive*) exec cp /run/e2e/bing-archive.json "$out" ;;
    *) exec cp /run/e2e/wallpaper-new.png "$out" ;;
esac
EOF
chmod 755 $E2E/bin/curl
echo "e2e fixtures ready"
