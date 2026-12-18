# mousecraft on Linux

Files in this directory:

- `70-mousecraft.rules`: udev rule tagging `/dev/uinput`, pointer event devices and listed
  mice that also register as keyboards with `uaccess`.
- `mousecraftd.service`: systemd user unit for the daemon.
- `install.sh`: installs or removes all of it for the current user.
- `io.github.oxakromax.mousecraft.desktop`: app menu entry.
- `kwin/mousecraft.js`: KWin script used for active-window reporting on KDE Plasma 6.

## Install

From the repository root, as your normal user (it asks for `sudo` only for the udev rule):

```sh
packaging/linux/install.sh
```

It builds a release, puts both programs in `~/.local/bin`, adds the app menu entry, the icon
and the systemd user unit, and starts the daemon now and with every desktop session. Run it
again to update. `packaging/linux/install.sh --uninstall` removes everything except your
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

While the logind session is inactive (VT switch or fast user switching), mousecraftd
releases all grabbed devices and injects nothing.

## Spawning programs

When mousecraftd runs under systemd (`INVOCATION_ID` is set) and `systemd-run` is on
`PATH`, `Run` actions are started through
`systemd-run --user --scope --collect --quiet --expand-environment=no -- <argv>` so they
live outside the daemon's service cgroup. Before systemd 254, which lacks that option, each
`$` is passed as `$$`. Otherwise they are spawned detached directly. A shell is never
involved, and a non-zero exit is logged.
