#!/bin/sh
# Install mousecraft for the current user, or remove it with --uninstall.
set -eu

app=io.github.oxakromax.mousecraft
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$here/../.." && pwd)
bin=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
rule=/etc/udev/rules.d/70-mousecraft.rules

usage() {
    echo "usage: install.sh [--no-build | --uninstall]"
    echo "  --no-build   install the binaries already in target/release"
    echo "  --uninstall  remove everything except your settings"
}

refresh_menu() {
    if command -v update-desktop-database >/dev/null; then
        update-desktop-database -q "$data/applications" || true
    fi
}

build=1
case "${1-}" in
    "") ;;
    --no-build) build=0 ;;
    --uninstall)
        systemctl --user disable --now mousecraftd.service 2>/dev/null || true
        rm -f "$bin/mousecraft" "$bin/mousecraftd" "$units/mousecraftd.service" \
            "$data/applications/$app.desktop" "$data/icons/hicolor/scalable/apps/$app.svg"
        systemctl --user daemon-reload
        refresh_menu
        if [ -e "$rule" ]; then
            sudo rm -f "$rule"
            sudo udevadm control --reload-rules
        fi
        echo "mousecraft removed. Your settings are still in ${XDG_CONFIG_HOME:-$HOME/.config}/mousecraft"
        exit
        ;;
    -h | --help) usage; exit ;;
    *) usage >&2; exit 2 ;;
esac

if [ "$(id -u)" = 0 ]; then
    echo "run this as your normal user, not as root" >&2
    exit 1
fi

if [ "$build" = 1 ]; then
    (cd "$root" && cargo build --release --locked -p mousecraft -p mousecraftd)
fi

if ! cmp -s "$here/70-mousecraft.rules" "$rule"; then
    echo "installing the udev rule (needs root)"
    sudo install -m 0644 "$here/70-mousecraft.rules" "$rule"
    sudo udevadm control --reload-rules
    sudo udevadm trigger --action=change --subsystem-match=input --property-match=ID_INPUT_MOUSE=1
    sudo udevadm trigger --action=change --sysname-match=uinput
    sudo udevadm settle
fi

install -Dm0755 -t "$bin" "$root/target/release/mousecraft" "$root/target/release/mousecraftd"
install -Dm0644 -t "$units" "$here/mousecraftd.service"
install -Dm0644 "$root/assets/mousecraft.svg" "$data/icons/hicolor/scalable/apps/$app.svg"
install -d "$data/applications"
# The menu may not have ~/.local/bin in its PATH.
sed "s|^Exec=.*|Exec=\"$bin/mousecraft\"|" "$here/$app.desktop" >"$data/applications/$app.desktop"
chmod 0644 "$data/applications/$app.desktop"
refresh_menu

systemctl --user daemon-reload
systemctl --user enable --quiet mousecraftd.service
systemctl --user restart mousecraftd.service
echo "mousecraft is running and starts at login. Open \"mousecraft\" from the app menu."
