#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the TkmViewer Flatpak and installs it for the current user.
#
#   packaging/linux/build-flatpak.sh            build and install
#   packaging/linux/build-flatpak.sh --bundle   also write target/ro.tribootech.taskmonitor.viewer.flatpak
#
# Needs flatpak, flatpak-builder, the Flathub remote, and flatpak-cargo-generator
# (FLATPAK_CARGO_GENERATOR may point to flatpak-cargo-generator.py instead).
set -eu

id=ro.tribootech.taskmonitor.viewer
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
gen=${FLATPAK_CARGO_GENERATOR:-flatpak-cargo-generator}

# Flatpak builds run offline: list every crate in Cargo.lock as a source.
case "$gen" in
    *.py) python3 "$gen" "$root/Cargo.lock" -o "$here/generated-cargo-sources.json" ;;
    *) "$gen" "$root/Cargo.lock" -o "$here/generated-cargo-sources.json" ;;
esac

flatpak-builder --user --install-deps-from=flathub --force-clean --install \
    --state-dir="$root/target/flatpak-builder" \
    --repo="$root/target/flatpak-repo" \
    "$root/target/flatpak-build" "$here/$id.yml"

if [ "${1:-}" = "--bundle" ]; then
    flatpak build-bundle "$root/target/flatpak-repo" "$root/target/$id.flatpak" "$id"
    echo "bundle: $root/target/$id.flatpak"
fi
echo "run: flatpak run $id"
