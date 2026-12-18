<img src="assets/mousecraft.svg" width="96" alt="">

# mousecraft

Per-application mouse button remapping for Linux and Windows, written in Rust.

Bind any mouse button to smooth scrolling with acceleration and inertia, key
combinations, other buttons, layers or programs, with a separate profile for every
app. A tiny daemon does the remapping; a GPUI settings app edits the profiles.

**Status:** early. It works on Linux with KDE Plasma 6 and real mice; the Windows build passes
its tests but has not been tried on real hardware yet.

![Settings window](docs/screenshots/settings-dark.png)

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
