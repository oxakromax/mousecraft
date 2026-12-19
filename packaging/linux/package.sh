#!/bin/sh
# Pack the binaries in target/release, with what install.sh needs, into
# mousecraft-VERSION-linux-ARCH.tar.gz. Usage: package.sh OUTPUT_DIR
set -eu

[ $# = 1 ] || { echo "usage: package.sh OUTPUT_DIR" >&2; exit 2; }
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$here/../.." && pwd)
mkdir -p "$1"
out=$(CDPATH='' cd -- "$1" && pwd)

version=$("$root/target/release/mousecraftd" --version)
name=mousecraft-${version##* }-linux-$(uname -m)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/$name"
cp "$root/target/release/mousecraft" "$root/target/release/mousecraftd" \
    "$here/install.sh" "$here/70-mousecraft.rules" "$here/mousecraftd.service" \
    "$here/io.github.oxakromax.mousecraft.desktop" "$here/README.md" \
    "$root/assets/mousecraft.svg" "$root/LICENSE-APACHE" "$root/LICENSE-MIT" "$work/$name/"
tar -C "$work" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"
echo "$out/$name.tar.gz"
