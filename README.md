<img src="assets/mousecraft.svg" width="96" alt="">

# mousecraft

Per-application mouse button remapping for Linux and Windows, written in Rust.

Bind any mouse button to smooth scrolling with acceleration and inertia, key
combinations, macros, other buttons, layers or programs, with a separate profile for
every app. A tiny daemon does the remapping; a GPUI settings app edits the profiles.

- **Macros:** record keys, clicks and pauses, or build them step by step. Play them once,
  a number of times, while the button is held, or until the next press (autoclicker).
- **Mice with many buttons:** side buttons beyond back and forward on Linux, and gaming
  mice whose buttons send keys. The settings app finds a button when you press it.

**Status:** early. It works on Linux with KDE Plasma 6 and real mice; the Windows build passes
its tests but has not been tried on real hardware yet.

![Settings window](docs/screenshots/settings-dark.png)

![Macro editor](docs/screenshots/settings-macro-editor.png)

## Install on Linux

You need systemd, a [Rust toolchain](https://rustup.rs) (1.95 or later) and the development
packages listed in [.github/workflows/gui.yml](.github/workflows/gui.yml) (Debian and Ubuntu
names). The first build takes several minutes.

```sh
git clone https://github.com/oxakromax/mousecraft
cd mousecraft
packaging/linux/install.sh
```

See [packaging/linux/README.md](packaging/linux/README.md) for what it installs, mice that
need an extra line in the udev rule, and how to remove it. Per-app profiles need KDE Plasma 6.

How it works: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
