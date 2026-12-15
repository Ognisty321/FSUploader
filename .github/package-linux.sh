#!/usr/bin/env bash
set -euo pipefail

binary=$1
out=$2
version=$(cargo metadata --no-deps --locked --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["packages"][0]["version"])')
test "$(dpkg --print-architecture)" = amd64
test -x "$binary"
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -r -- "$stage"' EXIT
chmod 755 "$stage"

install -Dm755 "$binary" "$stage/usr/bin/fsuploader"
install -Dm644 docs/icon.png "$stage/usr/share/pixmaps/fsuploader.png"
install -Dm644 .github/fsuploader.desktop "$stage/usr/share/applications/fsuploader.desktop"
mkdir "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<EOF
Package: fsuploader
Version: $version
Architecture: amd64
Section: net
Priority: optional
Maintainer: Ognisty321 <32206254+Ognisty321@users.noreply.github.com>
Homepage: https://github.com/Ognisty321/FSUploader
Depends: libc6 (>= 2.35), libgcc-s1, libfontconfig1, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libxcb-shm0, libxcb-xfixes0, libwayland-client0
Recommends: xdg-desktop-portal, xdg-utils
Description: Desktop uploader for multiple file hosts
 Send files to BuzzHeavier, Catbox, Gofile, Litterbox and Pixeldrain
 and copy the resulting links from a single queue.
EOF

dpkg-deb --root-owner-group -Zxz --build "$stage" "$out/FSUploader-Linux-amd64.deb"
tar --owner=0 --group=0 -czf "$out/FSUploader-Linux-x86_64.tar.gz" -C "$stage/usr/bin" fsuploader
cd "$out"
sha256sum FSUploader-Linux-amd64.deb FSUploader-Linux-x86_64.tar.gz > SHA256SUMS-Linux.txt
