# mousecraft on Linux

Files in this directory:

- `70-mousecraft.rules`: udev rule tagging `/dev/uinput` and pointer event devices with
  `uaccess`.
- `mousecraftd.service`: systemd user unit for the daemon.
- `kwin/mousecraft.js`: KWin script used for active-window reporting on KDE Plasma 6.

## Install

```sh
sudo install -m 0644 70-mousecraft.rules /etc/udev/rules.d/70-mousecraft.rules
sudo udevadm control --reload-rules
sudo udevadm trigger
install -Dm0644 mousecraftd.service ~/.config/systemd/user/mousecraftd.service
systemctl --user daemon-reload
systemctl --user enable --now mousecraftd.service
```

Replug already connected mice (or restart the graphical session) after installing the rule
so their event nodes receive the `uaccess` ACL.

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
`systemd-run --user --scope --collect --quiet -- <argv>` so they live outside the
daemon's service cgroup. Otherwise they are spawned detached directly.
