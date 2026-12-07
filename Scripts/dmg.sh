#!/bin/bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
dist="$root/dist"
mkdir -p "$dist"
stage=$(mktemp -d "$dist/.dmg.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT

export MACOSX_DEPLOYMENT_TARGET=14.0
"$root/Scripts/bundle.sh" --release "$stage/image/yt-rust.app"
ln -s /Applications "$stage/image/Applications"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "yt-rust" \
  -srcfolder "$stage/image" "$stage/yt-rust.dmg"
hdiutil verify "$stage/yt-rust.dmg"
mv -f "$stage/yt-rust.dmg" "$dist/yt-rust.dmg"
echo "Disk image saved to $dist/yt-rust.dmg"
