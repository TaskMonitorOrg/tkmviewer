#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds target/macos/TkmViewer.app, unsigned (see README.md, "macOS: app
# bundle", for signing and notarizing).
#
#   packaging/macos/build-app.sh               for this Mac's architecture
#   packaging/macos/build-app.sh --universal   Apple silicon + Intel; needs
#       rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
# CFBundleVersion takes numbers only: 2.0.0-alpha.1 becomes 2.0.0.
short=${version%%-*}

if [ "${1:-}" = "--universal" ]; then
    cargo build --release --target aarch64-apple-darwin
    cargo build --release --target x86_64-apple-darwin
    mkdir -p target/macos
    lipo -create -output target/macos/tkmviewer \
        target/aarch64-apple-darwin/release/tkmviewer \
        target/x86_64-apple-darwin/release/tkmviewer
    bin=target/macos/tkmviewer
else
    cargo build --release
    bin=target/release/tkmviewer
fi

app=target/macos/TkmViewer.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/tkmviewer"
cp assets/icon/tkmviewer.icns "$app/Contents/Resources/tkmviewer.icns"
cp COPYING "$app/Contents/Resources/COPYING"
sed -e "s/@VERSION@/$version/g" -e "s/@SHORT_VERSION@/$short/g" \
    "$here/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"
plutil -lint "$app/Contents/Info.plist" > /dev/null

echo "built $app (unsigned)"
