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
- **English and Spanish:** the settings app follows the system's language, or the one you
  pick at the top right.

**Status:** early. It works on Linux with KDE Plasma 6 and real mice; the Windows build passes
its tests but has not been tried on real hardware yet.

![Settings window](docs/screenshots/settings-dark.png)

![Macro editor](docs/screenshots/settings-macro-editor.png)

## Download

Every version is in [Releases](https://github.com/oxakromax/mousecraft/releases), with the
changes it brings and the SHA-256 of its files.

**Windows 10 and 11:** extract the `windows-x64.zip`, open `mousecraft.exe` and press "Start
daemon". The programs are not signed, so SmartScreen may ask before running them.

**Linux** (x86_64, systemd, glibc 2.35 or later): extract the `linux-x86_64.tar.gz` and, in
its folder, run:

```sh
./install.sh
```

The settings window also needs Vulkan drivers and the libxkbcommon, libxkbcommon-x11 and
libxcb libraries, which desktops normally have; the installer tells you if one is missing.

See [packaging/linux/README.md](packaging/linux/README.md) for what it installs, mice that
need an extra line in the udev rule, and how to remove it. Per-app profiles need KDE Plasma 6.

## Build from source

You need a [Rust toolchain](https://rustup.rs) (1.95 or later) and, on Linux, the development
packages listed in [.github/workflows/gui.yml](.github/workflows/gui.yml) (Debian and Ubuntu
names). The first build takes several minutes.

```sh
git clone https://github.com/oxakromax/mousecraft
cd mousecraft
packaging/linux/install.sh                          # Linux: build and install
cargo build --release -p mousecraft -p mousecraftd  # Windows: the programs end in target/release
```

How it works: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Releasing a version

In **Actions > Release > Run workflow**, choose which part of the version to raise. The
workflow raises it on `main`, builds the files and publishes them with the list of merged pull
requests. It needs green tests on `main`. If a run fails after raising the version, start a
new one with `none` instead of running the old one again.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
