# SplashShell

The SplashOS desktop: [Wayfire](https://wayfire.org) as the compositor and
`splash-shell`, a libadwaita shell written in Rust that looks and behaves
like GNOME. The same binary is also the login screen
(`splash-shell --greeter`, see [Login screen](#login-screen)).

- **Look** - GNOME 47's layout and sizes (32px top bar, 26px pills,
  the 24em search entry, a dash of 64px icons with 12px padding, 96px app
  grid icons - `src/layout.rs` has GNOME's overview math) with a quiet,
  Apple-like finish from SplashAdwaita: neutral frosted glass, flat controls,
  one hairline, soft shadows. Wayfire's `blur` plugin frosts what is behind
  (`[blur]` in `data/wayfire.ini`; `glass` there bends the rim, off by
  default); the overview's backdrop is the wallpaper blurred (like GNOME with
  "Blur my Shell"), made once by the shell (`wallpaper::blurred`) and drawn by
  the plugin.
- **Motion** - the overview's card shrinks on a critically damped spring while
  the dash and the search field glide in. Its clock starts at the first frame
  drawn and a slow frame cannot skip ahead (`MAX_FRAME_MS` in the plugin), so
  it also plays on a CPU renderer. Windows open from 92% of their size.
- **Top bar** - the Activities button with the workspace indicator (a pill
  for the current workspace, dots for the others; scroll to switch), the
  clock with a calendar, and the status icons (network, volume, battery)
  that open the quick settings. Opaque on the desktop, transparent in the
  overview.
- **Quick settings** - Settings (SplashOS Settings, GNOME's if it is
  missing), a screenshot, Edit, the battery level and the power button, which
  opens Log Out / Restart / Power Off; below, sliders over the whole width and
  the tiles two in a row (one by itself takes the row). A volume slider with mute (PipeWire via `wpctl`, live through
  `pactl subscribe`), a brightness slider when the machine has a backlight
  (sysfs, set through logind `SetBrightness`: no root), and the Wi-Fi tile:
  on/off plus the network list - connect to saved/open networks, enter a
  password for new ones (handed to `nmcli --ask` on stdin, never on its
  command line), click the connected one to disconnect
  (NetworkManager via `nmcli`, live through `nmcli monitor`). Battery from
  UPower; the parts without hardware stay hidden.
- **Laptop keys** - volume up/down/mute and brightness up/down (Wayfire
  `[command]` bindings -> `splash-shell --volume-up` ...) with a GNOME-style
  on-screen display.
- **Activities overview** (`Super`, or the Activities button) - a search
  field, the current workspace as a rounded card on a dark backdrop with
  its windows arranged inside by Wayfire's `scale` plugin, the
  neighbouring workspaces peeking in from the sides (click to switch), and
  the dash: favorites (Surf, Files, Media, Store, Terminal, Settings) | running apps | app grid.
  With more than two workspaces a strip of workspace thumbnails sits above
  the card (click one to switch). Scrolling switches workspaces;
  the window under the pointer has GNOME's close button on its corner, and
  middle-clicking a window closes it too. The desktop's widgets and icons
  are hidden while the overview is open. Dash and app grid icons have GNOME's
  right-click menu (Open / New Window, Pin to Dash / Unpin, Quit; pins are
  kept in `~/.config/splash-shell/favorites`), middle-click opens a new
  window. The app grid is paged sideways like GNOME's (rows x columns picked
  for the screen's shape, page dots).
  `Ctrl+Alt+T` opens the Terminal. `Super+A` / the grid
  button: all apps (refreshed when apps are installed or removed). Typing
  searches the apps, and with SplashSearch the files, by name and by what is
  in them (`src/found.rs`): pictures and videos that show it, a video opens at
  that moment. Enter opens the first. It says so when nothing was found, and
  when not every file was looked at yet. Mistyped words find what was meant:
  apps (`setings`), and files, with "Including results for" above them.
- **Live app icons** - the clock's icon shows the time (hands and all), the
  calendar's today's date, in the dash and the app grid. Any app can have
  one, animated if it likes, by shipping a script:
  `share/splashos/live/<desktop id>/main.rhai` (`src/iconscript.rs`).
- **App folders** (`src/appgrid.rs`, `src/folders.rs`) - drop an app on
  another in the app grid to put both in a folder, or use the app's menu;
  drop one beside an open folder to take it out, press the folder's name to
  change it, hold an app at the side of the screen to turn the page. An open
  folder is a square sheet of three by three apps, with pages when it has
  more. Kept in
  `~/.config/splash-shell/folders.json`.
- **Apps on their way** (`src/arriving.rs`) - an app the Store installs has
  its icon at once, grey, with a bar for how far it is. An offloaded app (gone
  to save space, its data kept) keeps its icon with an arrow: press it to
  download the app again. "Offload App" and "Uninstall…" are in the menu of
  apps from the Store. SplashStore's README has how the two talk.
- **Effects** (`src/effects.rs`) - Reduced Animations (`enable-animations` of
  `org.gnome.desktop.interface`) and Reduced Graphics (`reduced-graphics` of
  SplashAdwaita's `com.splashos.desktop`), both in Settings › Appearance, for
  Wayfire: its animations stop, its blur plugin is unloaded. Off, it gets the
  options of `wayfire.ini` back.
- **Desktop icons** (`src/desktopicons.rs`) - This PC, Home, Documents and
  the other folders, drives, the trash and what is in the Desktop folder, off
  until switched on in
  Settings › Desktop. `data/settings/com.splashos.Shell.json` declares the
  switches (installed in `share/splashos/settings`), Settings writes them to
  `~/.config/splashos/settings/com.splashos.Shell.json`. A double click opens
  one in the file manager; a drive is mounted first (`udisksctl`), its menu
  unmounts it. They can be dragged, keep their place, and make way for
  widgets, on the same grid. A rectangle drawn on the wallpaper selects
  several (Ctrl adds one or takes it away): they move, open and go to the
  trash together. Files dragged here from an app go to the Desktop folder,
  or to the folder, drive or trash whose icon they are dropped on
  (`src/ops.rs`, the same file as in SplashFiles): moved within a disk,
  otherwise or with Ctrl copied. Dragging icons is a drag as between apps
  too: files can be dropped in a window, on a folder icon or on the trash.
  Pictures and videos show what is in them (`src/thumbs.rs`, the same file
  as in SplashFiles). A folder has the color and the icon it was given in
  Files (`splash-folder` of SplashKit).
- **New files** (`src/newfile.rs`, the same file as in SplashFiles) - a right
  click on the desktop makes a folder, an empty text file, document or file,
  or a copy of a template: whatever is in `~/Templates` (`XDG_TEMPLATES_DIR`),
  with a menu for each folder in there. Files on the desktop open with their
  app and can be renamed and moved to the trash.
- **Widgets** (`src/widgets.rs`) - the same script can draw widgets on the
  desktop: right-click the desktop, Add Widget. Drag one to move it: the
  squares of the grid are seen, and an outline shows where it goes. There is
  one grid (`src/desk.rs`) for the widgets and the icons, with squares as
  large as fits the screen best: an icon has one, a small widget 2x2, a medium
  one 4x2 and a large one 4x4. Scripts can show pictures
  (`src/pictures.rs`), what the system knows (`src/sources.rs`), have parts
  to press, and show frames that a process of the app draws
  (`src/renderer.rs`). How to write all this is in the `manual` repository,
  `developer-manual/`; `splash-shell --preview` draws a frame to a picture.
- **GNOME gestures and shortcuts** - the top-left hot corner opens the
  overview; three-finger swipe up: overview, again: app grid, down: back;
  three-finger left/right: switch workspace (`vswipe`); `Super`+scroll
  switches workspaces; `Super+1..9` open (or focus) the dash's apps;
  `Super+N` the notifications and the calendar, `Super+S` the quick settings, `Alt+F2` the
  search, `Super+P` a login of Passwords, which is typed in the app in use; dragging a window to the top / side edge maximizes / tiles it;
  `Super+Up/Down/Left/Right` maximize, restore, tile.
- **Window buttons** (`src/windows.rs`) - minimize, maximize and close. A
  click on maximize opens a menu: fill, halves, quarters and center, squares
  to draw any other place on (the screen shows it meanwhile), full screen, always on top, on all workspaces, another workspace or monitor.
  Settings › Desktop has which buttons there are and whether maximize opens
  the menu or fills the screen. A double click on the title bar always fills.
  Minimized windows come back with `Alt+Tab` or their icon in the dash.
- **Tiling** (`src/tiling.rs`, `plugin/splash-tiling.cpp`) - windows share
  the screen instead of lying over each other: the first has one half, the
  others share the other half, in more columns when they do not fit (on a
  standing monitor above and below). Off until switched on in Settings ›
  Desktop, with the space between them, or in the quick settings. Drag a
  window over another one and they change places, drag an edge and the others
  make way. `Super`+arrows go to the window beside, with `Shift` they change
  places, `Super+T` lets a window float. Dialogs, windows of one size, always
  on top and on all workspaces float by themselves; a maximized one fills the
  screen until another is used. Not Wayfire's simple-tile: that forgets its
  layout whenever the number of workspaces changes, which it does all the time
  here.
- **Points at selected text** (`src/handles.rs`) - as on a phone: a point to
  grab at both ends of selected text, to change what is selected. One service
  for every toolkit, over the accessibility bus (AT-SPI): GTK 3 and 4 and
  Chromium's pages (Surf) are tested; Qt, Firefox and Electron speak it too.
  GTK 4 needs the additions in the gtk4 recipe. Not for passwords, and not
  where an app does not let its selection be changed. Settings › Desktop
  switches it.
- **Logins at a field** (`src/handles/logins.rs`) - a right click on a field
  to sign in with or for a one-time code, in any app, and Passwords opens a
  small menu there: Cut, Copy, Paste, Select All and "Passwords…"; only the last
  one next to a menu of the app itself. The `splash-windows` plugin tells of the
  click and the accessibility bus what is there; Passwords only hears where the
  field is and of which site. Tested with Discord in Vesktop (Electron, a
  Flatpak) and GTK 4. Surf has "Passwords…" in its own menu. Only while the
  points at selected text are on.
- **Workspaces** - dynamic like GNOME's (the used ones plus one empty one,
  kept by the plugin). `Super+Page Up/Down`
  or `Ctrl+Alt+Left/Right` switch, in the overview too, with `Shift` the
  window moves along.
- **Monitors** - like GNOME: the background on every monitor, the top
  bar, overview and on-screen display on the primary, which is chosen in
  Settings (the `splash-displays` plugin knows it; without it, the first).
  Plugging monitors in or out and mode changes are followed; workspace and
  overview calls go to the primary's Wayfire output.
- **Background** - Bing's image of the day, the same one the login screen
  shows (`/var/lib/splashos/wallpaper`, fetched by `splash-shell
  --update-wallpaper`; `src/wallpaper.rs` serves both). Decoded once off
  the main thread for all monitors; a new image replaces it live.
- **Login animation** - the login screen zooms out into black; the desktop
  zooms in out of black, the top bar slides down and the dash icons fly in
  from below the screen.

## splash-overview (Wayfire plugin, `plugin/`)

The overview's workspace strip is a Wayfire plugin (C++): the workspaces
as rounded cards (a GLES shader rounds them) on the blurred wallpaper the
shell hands it, a strip of thumbnails above them with more than two
workspaces, the windows spread out inside their cards, neighbours peeking
in. Click a window to pick it (it is focused and in front before the overview
closes), click a neighbour to slide to it, drag a window onto another card or
thumbnail to move it there (it shrinks and gets see-through; only its workspace
changes, never its place on the screen), click empty space or the current
thumbnail to close, scroll to switch workspaces (on the desktop
with Super held), middle-click a window to close it, or use the close button
that appears on the corner of the window under the pointer; while it is open it
takes vswitch's keys (`workspace_left` / `workspace_right`), since vswitch
cannot run then. An open that comes while another plugin holds the output
(vswitch still sliding, a window being moved) is retried for up to 1.5 s
instead of dropped. It also makes the workspaces dynamic like
GNOME's (the used ones plus one empty one, up to 16).

It renders below the TOP/OVERLAY layers and grabs input only up to the
WORKSPACE layer, so the shell's top bar, search field and dash stay on top
and clickable; its cards use their own workspace streams without the
shell's panels. The shell drives it over IPC (`splash-overview/open`,
`/close`, `/info`, `/set-layout`, `/set-backdrop`) and follows it through
`plugin-activation-state-changed`. Without the plugin the shell falls back
to Wayfire's `scale` plus cards drawn by its own background.

    meson setup plugin/build plugin && ninja -C plugin/build install

## splash-displays (Wayfire plugin, `plugin/`)

Sets the monitors up for Settings' Displays page: mode, scale, rotation,
VRR, on/off, mirroring, the primary, and where they stand. Positions and
sizes are in millimetres: the user can say how big a monitor is, when it
does not know that itself. With that the pointer crosses between monitors
at the height it had on the desk and keeps its speed, also between a 27"
1080p and a 27" 1440p monitor (`plugin/display-geometry.hpp`), and
"Same Size on Every Display" picks the scales.

The setup is kept per set of monitors in
`~/.config/splashos/displays.json`; a set without one follows
`wayfire.ini`. IPC: `splash-displays/get`, `/apply` (with `confirm`
seconds: it is taken back unless `/confirm` follows), `/revert`,
`/set-natural-pointer`. A `~/.config/wayfire.ini` of your own needs
`splash-displays` in its `plugins`.

## splash-windows (Wayfire plugin, `plugin/`)

Apps draw their own buttons and only ask to be maximized. This plugin takes
the place of Wayfire's window manager object; when such a request follows a
click on that window (not a double click, a drag or a shortcut) it tells the
shell, which opens its menu there. So it works in every app, Flatpaks too.
While no shell listens (`splash-windows/watch`) the button maximizes.
`splash-windows/do {id, action}` does what was picked. `Super+C`,
`Super+X` and `Super+V` copy, cut and paste: the app in use gets Ctrl+C and so
on, a terminal Ctrl+Shift+C. Settings › Keyboard switches them off
(`copy-paste-keys` in the shell's settings, `src/copykeys.rs`), apps keep their
own Ctrl keys either way. The plugin also makes a drag
between apps copy while Ctrl is held, and tells whether it is
(`splash-windows/ctrl`). A `~/.config/wayfire.ini`
of your own needs `splash-windows` in its `plugins`.

Every surface is a GTK4 window on wlr-layer-shell (gtk4-layer-shell). The
shell talks to Wayfire over its IPC socket (`ipc` + `ipc-rules` plugins):
it toggles `scale`, lists and focuses windows, and follows scale's state
through `plugin-activation-state-changed` events, so picking a window in
scale also closes the overview.

## Session

| File | Installed as | Role |
|------|--------------|------|
| `data/splash-session` | `/usr/bin/splash-session` | session launcher (environment, Flatpak data dirs, `wayfire -c ...`); `splash-session --shell`, run by `wayfire.ini`, starts the services of the session and the portal, then `splash-shell`, again when it crashes |
| `data/splash-session.target` | `/usr/lib/systemd/user/` | started by `splash-session --shell` before the shell; brings up `graphical-session.target`, which xdg-desktop-portal needs. A `~/.config/wayfire.ini` of your own needs the new `shell` line of `[autostart]` |
| `data/wayfire.ini` | `/usr/share/splashos/wayfire.ini` | default Wayfire config; `~/.config/wayfire.ini` wins |
| `data/com.splashos.power.gschema.xml` | `/usr/share/glib-2.0/schemas/` | when to sleep and what the power button does (`src/power.rs`, Settings › Power) |
| `data/10_splashos-input.gschema.override` | `/usr/share/glib-2.0/schemas/` | defaults of the keyboard and touchpad settings, the same as `wayfire.ini` (`src/input.rs` hands the user's to Wayfire) |
| `data/render-env` | `/usr/share/splashos/render-env` | GTK renderer choice (cairo only when Mesa would fall back to softpipe), sourced by the session and the greeter; also the keyboard layout of the login screen |
| `data/splashos.desktop` | `/usr/share/wayland-sessions/` | session entry |

The login screen (`splash-shell --greeter`) starts `/usr/bin/splash-session` through greetd. Wayfire
autostarts `splash-shell` (through `splash-session --shell`); `splash-shell --overview` / `--apps` (Wayfire
bindings) forward to the running shell.

## Login screen

`splash-shell --greeter` is the greetd greeter (`src/greeter/`), shown
fullscreen by cage. Modelled on the macOS login window: Bing's image of the
day as the background, a large clock, the users as avatars (AccountsService
pictures, initials otherwise), a pill password field that shakes on a wrong
password, and Sleep / Restart / Shut Down at the bottom. A successful login
zooms the login screen out into black; the desktop then zooms in from black
with its dash icons flying in.

Booting flows into it: its first frame is the boot screen's last picture
(the Splash Boot Manager logo plus the completed progress bar,
pixel-identical to `splash-boot-screen`), which then dissolves into the
login screen while the wallpaper settles from a slight zoom. With cage's
`CAGE_DEFER_OUTPUTS=1` (SplashOS cage patch) the display keeps the boot
screen until that first frame replaces it, so there is no black frame in
between.

| Piece | Role |
|-------|------|
| greetd | PAM, logind session, VT 1; runs the greeter as user `greeter` |
| cage | kiosk Wayland compositor for the greeter |
| `splash-shell --greeter` | user + password, or a finger on the fingerprint reader, then asks greetd to start `splash-session` |

While the password field is there, the login screen also logs in as
`fingerprint:NAME`: greetd (patched in BuildScripts) uses the PAM service
`greetd-fingerprint` for that. It is cancelled first when somebody enters a
password. Nothing shows without a reader, or when the user has no finger in
Settings → Accounts.

greetd config (`/etc/greetd/config.toml`, written by the desktop-splash
edition, simplified):

```toml
[terminal]
vt = 1

[default_session]
command = "env CAGE_DEFER_OUTPUTS=1 cage -d -s -- splash-shell --greeter"
user = "greeter"
```

The logo is read from `/usr/share/splashos/boot-logo-static.raw`
(installed by SplashBootScreen).

### Wallpaper

`splash-greeter-wallpaper.timer` runs `splash-shell --update-wallpaper` as
the greeter user shortly after boot and every 3 hours. It asks Bing for its
last eight images of the day, picks the newest one whose title or credit
reads like a nature photo (newest overall otherwise), and stores the UHD
version as `/var/lib/splashos/wallpaper/current.jpg` + `current.json`
(world-readable: the desktop shows the same image). The login screen shows
the cached image immediately (a dark gradient before the first download)
and crossfades when a new one arrives; the desktop swaps it in. The
desktop's login animation waits for the image to decode (at most 1.5 s).

### Development

    SPLASH_GREETER_WALLPAPER_DIR=/tmp/wp target/release/splash-shell --update-wallpaper
    SPLASH_GREETER_DEMO=1 SPLASH_GREETER_LOGO=path/to/boot-logo-static.raw \
        SPLASH_GREETER_WALLPAPER_DIR=/tmp/wp target/release/splash-shell --greeter

Demo mode runs windowed without greetd and accepts the password `splash`.

The first-frame test compares against `splash-boot-screen` renders:

    SPLASH_TEST_LOGO=boot-logo-static.raw \
    SPLASH_TEST_REF_1280x800=ref-1280x800.bin cargo test

(`ref-*.bin`: `SPLASH_TEST_XRES=1280 SPLASH_TEST_YRES=800 FB0=ref-1280x800.bin
SPLASH_TEST_PROGRESS=1 splash-boot-screen` on a zero-filled file.)

## Tests

Unit tests (pure logic: greetd protocol against a fake greetd, image of the
day against a fake curl, nmcli/wpctl parsing, layout, app search, the boot
picture):

    cargo test
    tests/gui.sh                    # and those that need a display, on a virtual one
    COVERAGE=1 tests/gui.sh         # with line coverage (cargo-llvm-cov)

`gui.sh` works with a real pointer (XTest, through python3 and libXtst) in
the app grid, the overview and the desktop icons; it needs xvfb-run and
dbus-run-session.

The splash-displays plugin has a unit test (`meson test -C plugin/build`)
and a test in the image's own Wayfire, headless, with virtual monitors:

    tests/displays/run.py --root /mnt/image --build plugin/build

The points at the ends of selected text are tried in a real Wayfire too,
with apps in GTK 3 and 4: select, drag either end, look at the picture *while*
one is held (two points, never three), over several lines, with the window
moving, another one in front, on a second monitor, switched off in Settings:

    cargo build && tests/handles/run.py            # about 80 seconds
    tests/handles/run.py --gtk 4.0 -k held --out /tmp/handles   # some, with pictures

It runs on every push (`.github/workflows/handles.yml`). It needs the GTK and
libadwaita of SplashOS: plain GTK 4 does not tell where the characters of an
entry are.

End-to-end tests (`tests/e2e/`) boot the real SplashOS image in QEMU/KVM,
read-only (`snapshot=on`), and drive it like a user through QMP (keyboard,
pointer, screenshots) and a root shell on the serial port: login screen
(user list, wrong password, image of the day, a fake greetd, demo mode,
sleep, restart, shut down) and desktop (overview, search, app grid, dash,
windows, workspaces, calendar, quick settings with audio, brightness,
battery and Wi-Fi, system buttons, log out, the fallback without the
splash-overview plugin). Hardware the VM lacks is faked in the guest
(`tests/e2e/guest/`: nmcli, UPower, a backlight).

    sudo python3 -B tests/e2e/run.py            # /dev/vda3, the image's own /boot kernel
    sudo python3 -B tests/e2e/run.py -k wifi    # a subset (boot + login always run)
    tests/e2e/coverage.sh                       # the same with line coverage (uses sudo)

`coverage.sh` builds an instrumented `splash-shell` and the unit tests in the
image's chroot (its own rustc and libraries), shares the binary into the VM
over 9p, collects every process's profile and writes an llvm-cov report to
`e2e-out/coverage/index.html` (needs `rustup component add llvm-tools`).
Screenshots, the serial log and the guest journal land in `e2e-out/`.

The image may stay mounted on the host: the harness checkpoints it first
(fsfreeze) and the guest boots with `rootflags=noload fsck.mode=skip`.

### The whole system

`tests/e2e/distro.py` starts SplashOS as a new computer would - an empty data
disk, no fixtures - and uses the rest of it. Every suite has a VM of its own:

| Suite | What it does |
|---|---|
| `system` | first start, services, network, passwords, the registry, what a restart keeps (`/home`) and takes back (`/etc`, `/usr`), switching off |
| `apps` | every `com.splashos.*` app in the image opens a window with something in it, and closes |
| `work` | runs a command in Terminal, saves a text, opens the file chooser through the portal, calculates, opens a page with a script in Surf, plays a sound |
| `desktop` | the desktop shell (the suite above) |

Each ends with a look at the journal: nothing crashed, and nothing waited in
vain for a service.

    tests/e2e/image.py --out /tmp/image                # this system as an image, no root needed
    tests/e2e/run.py --image /tmp/image --suite all    # or --suite system --suite work ...

    # a new build in the whole system, before it is installed
    tests/e2e/image.py --out /tmp/image --with target/release/splash-shell=/usr/bin/splash-shell

`image.py` leaves out what `mkupdate.sh` leaves out, and everything personal:
`/var`, `/home`, saved networks, keys, passwords. Without root the few files
only root can read are missing too (`image.json` names them; printing).

With `/dev/kvm` the VM is fast. Without it QEMU emulates the processor and all
waits are six times as long (`SPLASH_E2E_SLOW`). That is worth a run too: the
emulated processor has no AVX-512, so it shows what was built for the build
machine only. `$QEMU` names a QEMU that is not in the `PATH`.

Not covered: the installer (it has its own tests with loop devices), the Splash
Boot Manager, and real hardware.

## Build

    cargo build --release

Needs gtk4, SplashAdwaita (the SplashOS libadwaita: the panel, quick
settings, dash and app grid styles and the `AdwFeatureToggle` /
`AdwWorkspaceIndicator` widgets come from it; `src/adwx.rs` binds the
widgets, looked up at run time) and gtk4-layer-shell (C library, >= 1.0).
Install SplashAdwaita into `.devdeps/` as well:

    meson setup _build --prefix=$PWD/../SplashShell/.devdeps --libdir=lib \
        -Dintrospection=disabled -Dvapi=false   # in SplashAdwaita
    ninja -C _build install
 Without a
system gtk4-layer-shell, install it into the git-ignored `.devdeps/`:

    meson setup build --prefix=$PWD/../SplashShell/.devdeps --libdir=lib \
        -Dintrospection=false -Dvapi=false     # in the gtk4-layer-shell source
    ninja -C build install
    PKG_CONFIG_PATH=$PWD/.devdeps/lib/pkgconfig \
    RUSTFLAGS="-C link-arg=-Wl,-rpath,$PWD/.devdeps/lib" cargo build --release

## Notifications

The shell is the desktop's notification service
(`org.freedesktop.Notifications`, `src/notify.rs`). Apps that use GLib's
`GNotification`, libnotify or the Flatpak portal need nothing else.
Those of the other computers of a SplashOS account come from
[SplashLink](https://github.com/MVDW-SplashOS/SplashLink), and say which computer
they are from; it may also close those of apps here, when they were dismissed there.

- A banner under the top bar, one at a time, for five seconds. It stays while
  the pointer is on it; an urgent one stays until it is answered and also
  shows over fullscreen windows.
- All of them wait in the clock's menu (`Super+N`), until the shell ends;
  a dot next to the clock says that there are new ones.
- *Do Not Disturb* in that menu keeps banners away, except urgent ones.
- A click does what the app asked for, or else goes to the app (from the
  `desktop-entry` hint).

## App indicators

The tray icons of apps (StatusNotifierItem: KDE, Qt, Electron and
libappindicator apps, `src/tray.rs`) are left of the status icons, with their
label. A click opens the app's window, or its menu when it has nothing to
open; the right button always opens the menu. The middle button and
scrolling go to the app. Pictures in menus are not shown; the old X11 tray
does not exist on Wayland.

## More in the quick settings

After GNOME's [Quick Settings Tweaks](https://github.com/qwreey/quick-settings-tweaks)
extension; the code is new.

- **What is playing** (`src/media.rs`): any MPRIS player, with its cover, the
  buttons and the position. The card takes the colour of the cover; scroll
  when there are several.
- **Sound page** (the arrow at the volume, `src/mixer.rs`): the output, the
  microphone, and the volume of every app that plays.
- **Microphone**: its volume while an app records, and an orange icon in the
  bar.
- **Do Not Disturb**.
- **Edit** (the pencil, `src/qslayout.rs`): hide and move what is there, hide
  status icons, and have the notifications here instead of next to the
  calendar. Kept in `~/.config/splash-shell/quick-settings`.

## Screenshots and recordings

As in GNOME (`src/screenshot.rs`, `src/capture.rs`, `src/recorder.rs`,
`src/soundtrack.rs`).

| Keys | |
|------|---|
| `Print`, or the camera in the quick settings | holds the screen still and asks: an area (`S`), a monitor (`C`) or a window (`W`); a picture or a film (`V`), with the pointer (`P`), what the computer plays (`A`) and the microphone (`M`); `Enter` or `Space` takes it, `Escape` does not |
| `Shift+Print` | all monitors, right away |
| `Alt+Print` | the window in use, by itself |
| `Ctrl+Alt+Shift+R` | the same question for a film, and the end of one |

- Pictures are PNGs in `Pictures/Screenshots` and on the clipboard.
- `D`, or the pencil, draws on the picture before it is taken
  (`src/markup.rs`): black bars or pixelated blocks over what nobody should
  see, a pen, a highlighter, arrows, boxes and numbers that count up by
  themselves (`1` to `7`), with `Ctrl+Z`. A
  block is one average colour with some chance in it: unlike a blur or real
  pixels, it cannot be undone, but it does tell how dark the place was; a bar
  does not. Drawing on a window stays with that window.
- Films are in `Videos/Screencasts`: VP8 in WebM, at most 30 pictures a
  second; MPEG-4 in MP4 when ffmpeg has no libvpx. The red button in the top
  bar shows how long it takes already and ends it.
- A film has the sound of the computer, unless that is switched off, and of
  the microphone when that is switched on: together in one Vorbis track. It
  comes from `parecord` (PipeWire) and follows the default devices; what
  gives no sound is silence, and the notification says so.
- Monitors and the clipboard go over wlr-screencopy and wlr-data-control. A
  window comes from the `splash-capture` Wayfire plugin (`plugin/`), also
  when others lie over it. A `~/.config/wayfire.ini` of your own needs
  `splash-capture` in its `plugins` and the `[command]` lines; without the
  plugin a window is cut out of the screen.

The test `on_a_compositor` needs a wlroots compositor and changes its
clipboard: run it on a headless one.

## Not there yet

Bluetooth /
power-profile / airplane-mode / dark-style tiles, a lock screen (Wayfire
`session-lock`, `Super+L`), GNOME's Alt+Tab app switcher (Wayfire's
`switcher` stands in), window titles / close buttons / app icons on the
overview's window previews, dragging apps from the grid to the dash or to a
workspace, the workspace switch following touchpad fingers in
the overview, the end-session dialogs, multi-monitor top
bars, keyboard navigation inside the overview, the screenshot and screencast
portals (apps that take or share the screen), a polkit agent. Flatpak apps use the runtime's libadwaita, so
their sidebars are not frosted.
