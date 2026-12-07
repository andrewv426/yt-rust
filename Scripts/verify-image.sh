#!/bin/bash
# Run inside a logged-in macOS guest with a copy of the release image.
set -euo pipefail
if [[ $(/usr/sbin/sysctl -n hw.model) != VirtualMac* ]]; then
  echo "This launch check runs inside a macOS VM. Use Scripts/vm-selftest.sh --verify-image [path] from the host." >&2
  exit 2
fi
image=${1:?Pass the path to the disk image}
results=${2:?Pass a directory for the launch evidence}
mkdir -p "$results"
work=$(mktemp -d)
work=$(cd "$work" && pwd -P)
mount="$work/mounted"
attached=0
pid=
cleanup() {
  if [[ -n $pid ]]; then kill "$pid" 2>/dev/null || true; fi
  if ((attached)); then hdiutil detach "$mount" -quiet || return; fi
  rm -rf "$work"
}
trap cleanup EXIT
mkdir "$mount"
hdiutil verify "$image" >>"$results/verify.log"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image" >/dev/null
attached=1
codesign --verify --strict --deep "$mount/yt-rust.app"
[[ $(readlink "$mount/Applications") == /Applications ]]
ditto "$mount/yt-rust.app" "$work/yt-rust.app"
hdiutil detach "$mount" -quiet
attached=0
codesign --verify --strict --deep "$work/yt-rust.app"
open -n --stdout "$results/app.log" --stderr "$results/app.log" "$work/yt-rust.app"
# Match the executable inside this installation, even if a user has another copy open.
for ((attempt=0; attempt<50; attempt++)); do
  pid=$(ps -axo pid=,comm= | awk -v app="$work/yt-rust.app/Contents/MacOS/yt-rust" '$2 == app { pid=$1 } END { if (pid) print pid }')
  [[ -z $pid ]] || break
  sleep .1
done
[[ -n $pid ]] || { echo "Release app exited before opening a window" >&2; exit 1; }
window=$(swift - "$pid" <<'SWIFT'
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments[1])!
for _ in 0..<40 {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    if let window = windows.first(where: {
        $0[kCGWindowOwnerPID as String] as? Int == pid &&
        $0[kCGWindowLayer as String] as? Int == 0 &&
        (($0[kCGWindowBounds as String] as? [String: Double])?["Width"] ?? 0) >= 820
    }), let id = window[kCGWindowNumber as String] as? Int {
        print(id)
        exit(0)
    }
    Thread.sleep(forTimeInterval: 0.25)
}
exit(1)
SWIFT
)
screencapture -x -o -l"$window" "$results/release.png"
test -s "$results/release.png"
echo "Verified the image, copied its signed app, detached the volume and launched the installed release window." | tee -a "$results/verify.log"
