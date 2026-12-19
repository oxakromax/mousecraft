# mousecraft on Linux

Files in this directory (the last two are only in the repository):

- `70-mousecraft.rules`: udev rule tagging `/dev/uinput`, pointer event devices, listed
  mice that also register as keyboards and the keyboard interfaces of listed gaming mice
  with `uaccess`.
- `mousecraftd.service`: systemd user unit for the daemon.
- `install.sh`: installs or removes all of it for the current user.
- `io.github.oxakromax.mousecraft.desktop`: app menu entry.
- `package.sh`: puts a built release and these files in one archive.
- `kwin/mousecraft.js`: KWin script used for active-window reporting on KDE Plasma 6.

## Install

Run it as your normal user; it asks for `sudo` only for the udev rule. In the folder of an
extracted release archive:

```sh
./install.sh
```

From the repository root, which builds a release first and needs the
[Rust toolchain](https://rustup.rs):

```sh
packaging/linux/install.sh
```

It puts both programs in `~/.local/bin`, adds the app menu entry, the icon
and the systemd user unit, and starts the daemon now and with every desktop session. Run it
again to update. With `--uninstall` it removes everything except your
settings. The udev rule is shared by all accounts of the PC, so removing it stops mousecraft
for the others too.

The service is tied to `graphical-session.target`. KDE Plasma and GNOME start it; a window
manager launched without systemd integration does not, so start `mousecraftd` from its own
autostart there.

If the status still says `permission denied`, replug the mouse or reboot.

## Mice that also register as keyboards

Many wireless mice (for example the Logitech G703, `046d:4086`) expose one event node that
udev classifies as both a mouse and a keyboard. So do keyboard and touchpad combos, so such a
node is used only when it is listed in the udev rule, which sets `MOUSECRAFT_MOUSE=1`.
Otherwise the status shows `skipped <name>: combined mouse and keyboard node`.

The rule lists Logitech LIGHTSPEED mice. To add your own mouse, find the `eventN` node of the
skipped device and its ids:

```sh
grep -H . /sys/class/input/event*/device/name
cat /sys/class/input/eventN/device/id/vendor /sys/class/input/eventN/device/id/product
```

Then put a line like this in a file of your own, `/etc/udev/rules.d/71-mousecraft-local.rules`
(updates replace `70-mousecraft.rules`), using the four digit lowercase values. Run
`sudo udevadm control --reload-rules` and replug the mouse:

```
SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_MOUSE}=="1", ATTRS{id/vendor}=="xxxx", ATTRS{id/product}=="yyyy", ENV{MOUSECRAFT_MOUSE}="1", TAG+="uaccess"
```

Only add devices that are mice: the rule makes every key of that node readable to your
session, and all of its keys and axes pass through the clone.

Over Bluetooth a mouse reports a different id than through its receiver or cable, so that id
must be added separately.

## Side buttons that send keys

Many gaming mice send their side buttons as keyboard keys, through a second event node that
udev classifies as a keyboard only. To bind those keys (`key_f13` and the like), mousecraft
has to grab that node, and it only does so when the udev rule sets
`MOUSECRAFT_MOUSE_KEYS=1` on it. Every other keyboard is ignored. The node is grabbed only
while the config binds a key trigger or the app is identifying a button.

The rule lists Razer Naga mice and the Logitech G600, G604, G700 and G700s; they were taken
from the openrazer and libratbag sources and have not been tried on the hardware. After
installing or updating the rule by hand, replug the mouse or reboot; `install.sh` does not need it.

The wireless Naga Pro (`1532:0090`), Naga V2 Pro (`1532:00a8`) and Naga V2 HyperSpeed
(`1532:00b4`) are not listed, because a Razer keyboard can be paired to the same receiver and
would be readable too. With the cable, the Naga Pro and Naga V2 Pro work as they are. If you
never pair a keyboard to that receiver, add its id yourself as shown below.

To add your own mouse, find the ids as above and put this line in
`/etc/udev/rules.d/71-mousecraft-local.rules`:

```
SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_KEYBOARD}=="1", ENV{ID_INPUT_MOUSE}!="1", ATTRS{id/vendor}=="xxxx", ATTRS{id/product}=="yyyy", ENV{MOUSECRAFT_MOUSE_KEYS}="1", TAG+="uaccess"
```

`udevadm info /dev/input/eventN` shows whether the property is set. Never use the ids of a
keyboard, or of a receiver that has a keyboard paired to it.

A key trigger is one of the keys mousecraft knows by name; other keys pass through. Left and
right Ctrl, Shift, Alt and Super are the same trigger.

## Other remappers and virtual devices

Devices under `/sys/devices/virtual/input` (input-remapper and other remappers, and our own
clones) are never grabbed. Setting `MOUSECRAFT_ALLOW_VIRTUAL=1` lifts this; it exists for the
integration test. A mouse already grabbed by another program is reported as
`<name> is in use by another program` and retried with a growing delay (1 s to 60 s).

## Known limitation

libinput older than 1.30 can merge a synthesized double click into a single click.

## Security note

The udev rule grants `uaccess` on `/dev/uinput`. That lets **any process running as the
active local user create uinput devices**, including virtual keyboards, and therefore
inject input system-wide. This is required for mousecraft's virtual mouse clones and its
virtual keyboard device; only install it on trusted single-user desktops.

The keyboard interfaces listed in the rule also get `uaccess`, so **any process of the active
local user can read the keys they send**, and grab them. That is only the mouse's own keys,
including any macro typed by its onboard memory.

While the logind session is inactive (VT switch or fast user switching), mousecraftd
releases all grabbed devices and injects nothing.

## Spawning programs

When mousecraftd runs under systemd (`INVOCATION_ID` is set) and `systemd-run` is on
`PATH`, `Run` actions are started through
`systemd-run --user --scope --collect --quiet --expand-environment=no -- <argv>` so they
live outside the daemon's service cgroup. Before systemd 254, which lacks that option, each
`$` is passed as `$$`. Otherwise they are spawned detached directly. A shell is never
involved, and a non-zero exit is logged.
