#!/bin/sh
# Install mousecraft for the current user, or remove it with --uninstall.
# Works from the repository, where it builds first, and from a release archive,
# where the programs are next to this script.
set -eu

app=io.github.oxakromax.mousecraft
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
if [ -x "$here/mousecraftd" ]; then
    root=
    built=$here
    logo=$here/mousecraft.svg
else
    root=$(CDPATH='' cd -- "$here/../.." && pwd)
    built=$root/target/release
    logo=$root/assets/mousecraft.svg
fi
bin=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
rule=/etc/udev/rules.d/70-mousecraft.rules

usage() {
    echo "usage: install.sh [--no-build | --uninstall]"
    echo "  --no-build   install the binaries already in target/release"
    echo "  --uninstall  remove everything except your settings"
}

die() {
    echo "install.sh: $*" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

refresh_menu() {
    if has update-desktop-database; then
        update-desktop-database -q "$data/applications" || true
    fi
    # GTK trusts an old icon cache unless the theme folder is newer.
    if [ -d "$data/icons/hicolor" ]; then
        touch "$data/icons/hicolor"
    fi
}

uninstall() {
    systemctl --user disable --now mousecraftd.service ||
        echo "could not stop the service; if mousecraftd still runs, log out" >&2
    rm -f "$bin/mousecraft" "$bin/mousecraftd" "$units/mousecraftd.service" \
        "$data/applications/$app.desktop" "$data/icons/hicolor/scalable/apps/$app.svg"
    systemctl --user daemon-reload || true
    refresh_menu
    if [ -e "$rule" ]; then
        sudo rm -f "$rule"
        sudo udevadm control --reload-rules
        echo "The access the udev rule gave to your mice ends when you reboot."
    fi
    echo "mousecraft removed. Your settings are still in $config/mousecraft"
}

[ $# -le 1 ] || { usage >&2; exit 2; }
mode=${1:-install}
case "$mode" in
    install | --no-build | --uninstall) ;;
    -h | --help) usage; exit ;;
    *) usage >&2; exit 2 ;;
esac

[ "$(id -u)" != 0 ] || die "run this as your normal user, not as root"
has systemctl || die "systemd is required"
# The service sees the user manager's environment, which can differ from this shell's.
manager=$(systemctl --user show-environment 2>/dev/null) || manager=
config=$(printf '%s\n' "$manager" | sed -n 's/^XDG_CONFIG_HOME=//p')
config=${config:-$HOME/.config}
units=$config/systemd/user

if [ "$mode" = --uninstall ]; then
    uninstall
    exit
fi

[ -n "$manager" ] || die "cannot reach your systemd user session; run this from your desktop"
case "$bin" in
    *[!A-Za-z0-9/._\ @+-]*) die "unsupported characters in $bin" ;;
esac
new_rule=0
if ! cmp -s "$here/70-mousecraft.rules" "$rule"; then
    new_rule=1
    has sudo || die "sudo is needed to install the udev rule in $rule"
fi

if [ "$mode" = install ] && [ -n "$root" ]; then
    has cargo || die "cargo is needed to build; see https://rustup.rs"
    # Without the old files, a build that lands elsewhere cannot pass unnoticed.
    rm -f "$built/mousecraft" "$built/mousecraftd"
    (cd "$root" && cargo build --release --locked --target-dir "$root/target" \
        -p mousecraft -p mousecraftd)
fi
for program in mousecraft mousecraftd; do
    [ -x "$built/$program" ] || die "$built/$program does not exist"
done

if [ "$new_rule" = 1 ]; then
    echo "installing the udev rule (needs root)"
    if [ -e "$rule" ]; then
        # Not ending in .rules, so udev ignores it.
        sudo cp "$rule" "$rule.old"
        echo "the previous rule is in $rule.old; keep your own lines in 71-mousecraft-local.rules"
    fi
    sudo install -m 0644 "$here/70-mousecraft.rules" "$rule"
    sudo modprobe uinput || true
    sudo udevadm control --reload-rules
    # Mice, and the keyboard nodes that some gaming mice have.
    sudo udevadm trigger --action=change --subsystem-match=input \
        --property-match=ID_INPUT_MOUSE=1 --property-match=ID_INPUT_KEYBOARD=1
    sudo udevadm trigger --action=change --sysname-match=uinput
    sudo udevadm settle
fi

install -Dm0755 -t "$bin" "$built/mousecraft" "$built/mousecraftd"
install -Dm0644 -t "$units" "$here/mousecraftd.service"
install -Dm0644 "$logo" "$data/icons/hicolor/scalable/apps/$app.svg"
install -d "$data/applications"
# The menu may not have ~/.local/bin in its PATH.
sed "s|^Exec=.*|Exec=\"$bin/mousecraft\"|" "$here/$app.desktop" >"$data/applications/$app.desktop"
chmod 0644 "$data/applications/$app.desktop"
refresh_menu

systemctl --user daemon-reload
systemctl --user enable --quiet mousecraftd.service
systemctl --user restart mousecraftd.service
sleep 1
if ! systemctl --user is-active --quiet mousecraftd.service; then
    die "installed, but the service does not stay up; see: journalctl --user -u mousecraftd"
fi
missing=$(ldd "$bin/mousecraft" 2>/dev/null | sed -n 's/^[[:space:]]*\(.*\) => not found$/\1/p' | tr '\n' ' ')
[ -z "$missing" ] || echo "warning: the settings window needs these libraries: $missing" >&2
[ -w /dev/uinput ] || echo "warning: no access to /dev/uinput yet; reboot to finish" >&2
echo "mousecraft is running and starts with your desktop. Open \"mousecraft\" from the app menu."
