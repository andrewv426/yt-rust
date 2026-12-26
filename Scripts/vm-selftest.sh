#!/bin/bash
# Starts a headless Tart guest and runs the checkout under test, including local edits.
# Modes:
#   --preflight     check guest desktop session, SDK, Cargo, and rustc only
#   --backend-only  run cargo test --locked in the guest without GUI/bundle inputs
#   --player-smoke  run the packaged live player and guest Keychain probe
#   --oauth-smoke   click Connect, follow the guest browser, and verify a denied callback
#   --foreground    run the full UI self-test on the guest desktop (default)
#   --verify-image [path]  open a copy of a release DMG’s app in the guest
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
vm=${YTRUST_VM:-flotion-test}
appearance=${YTRUST_SELFTEST_APPEARANCE:-dark}
case "$appearance" in
  dark|light) ;;
  *) echo "YTRUST_SELFTEST_APPEARANCE must be light or dark" >&2; exit 2 ;;
esac
TART=${TART:-tart}
export PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"

usage() { echo "Usage: $0 [--preflight | --backend-only | --player-smoke | --oauth-smoke | --foreground | --verify-image [path]]" >&2; exit 2; }
case "${1-}" in
  ""|--foreground) mode=foreground ;;
  --preflight) mode=preflight ;;
  --player-smoke) mode=player-smoke ;;
  --oauth-smoke) mode=oauth ;;
  --backend-only) mode=backend ;;
  --verify-image) mode=image ;;
  *) usage ;;
esac
if [[ $mode == image ]]; then
  (( $# <= 2 )) || usage
  image=${2:-"$root/dist/yt-rust.dmg"}
  [[ $image == /* ]] || image="$PWD/$image"
  [[ -f $image ]] || { echo "Missing disk image: $image" >&2; exit 2; }
else
  (( $# <= 1 )) || usage
fi

guest() { "$TART" exec "$vm" "$@"; }

# Tart's configuration reports power state but not the active run flags.
# For an existing instance, accept only an identifiable headless Tart invocation.
running_headless() {
  local pid executable
  for pid in $(pgrep -x tart); do
    executable=$(ps -p "$pid" -o comm=) || continue
    if ps -ww -p "$pid" -o command= | awk -v vm="$vm" -v prefix="$executable run " '
      index($0, prefix) == 1 {
        $0 = substr($0, length(prefix) + 1)
        for (i = 1; i <= NF; i++) {
          if ($i == "--no-graphics" || $i == "--no-audio" || $i == "--no-clipboard" || $i == "--no-usb-accessories") flags[$i] = 1
          else name = name (name == "" ? "" : " ") $i
        }
        found = name == vm && flags["--no-graphics"] && flags["--no-audio"] && flags["--no-clipboard"] && flags["--no-usb-accessories"]
      }
      END { exit !found }'; then return 0; fi
  done
  return 1
}

run_dir=
out=
boot_pid=
cleaned=0
reported=0
collect_and_clean() {
  (( cleaned == 0 )) || return 0
  cleaned=1
  local copy_status=0
  if [[ -n ${run_dir:-} && $run_dir == /tmp/yt-rust.* ]]; then
    if [[ $mode != backend ]]; then
      guest pkill -f "^(/private)?$run_dir/YtRust[.]app/Contents/MacOS/" >/dev/null 2>&1 || true
    fi
    if guest test -d "$run_dir/results" >/dev/null 2>&1; then
      guest tar -cf - -C "$run_dir/results" . 2>/dev/null | tar -xf - -C "$out" 2>/dev/null || copy_status=1
    fi
    if (( copy_status != 0 )); then
      echo "Could not collect test artifacts. Guest results retained in $run_dir/results" >&2
      return 1
    fi
    guest rm -rf "$run_dir" >/dev/null 2>&1 || true
  fi
}
cleanup_on_exit() {
  local rc=$?
  trap - EXIT
  collect_and_clean || rc=1
  if (( rc != 0 && reported == 0 )) && [[ -n $out ]]; then echo "Results: $out" >&2; fi
  if [[ -n $boot_pid ]]; then
    if kill -0 "$boot_pid" 2>/dev/null; then
      echo "Stopping $vm (started by this test)."
      "$TART" stop "$vm" || { kill -TERM "$boot_pid" 2>/dev/null || true; rc=1; }
    fi
    wait "$boot_pid" 2>/dev/null || true
  fi
  rm -f "$lock"
  exit "$rc"
}

# shlock reclaims locks left by dead runners. All modes use the same per-user, per-VM lock.
vm_key=$(printf '%s' "$vm" | shasum -a 256 | cut -d' ' -f1)
lock="${TMPDIR:-/tmp}/yt-rust-tart-$UID-$vm_key.lock"
shlock -p "$$" -f "$lock" || { echo "Another test runner is using $vm." >&2; exit 2; }
trap cleanup_on_exit EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

state=$("$TART" get "$vm" --format json | plutil -extract State raw -o - -)
case "$state" in
  stopped)
    echo "Starting $vm headless."
    "$TART" run "$vm" --no-graphics --no-audio --no-usb-accessories --no-clipboard </dev/null &
    boot_pid=$!
    ;;
  running)
    running_headless || { echo "$vm is already running with unverified isolation. Use another prepared guest via YTRUST_VM." >&2; exit 2; }
    echo "Using existing headless guest $vm."
    ;;
  *) echo "$vm is $state. Use a stopped or headless running guest." >&2; exit 2 ;;
esac
deadline=$((SECONDS + 120))
until { /usr/bin/perl -e 'alarm 5; exec @ARGV' "$TART" exec "$vm" true; } >/dev/null 2>&1; do
  if [[ -n $boot_pid ]] && ! kill -0 "$boot_pid" 2>/dev/null; then
    echo "Tart exited before $vm became ready." >&2; exit 1
  fi
  (( SECONDS < deadline )) || { echo "Timed out waiting for the guest agent in $vm." >&2; exit 1; }
  sleep 1
done
if [[ -n $boot_pid ]] && ! kill -0 "$boot_pid" 2>/dev/null; then
  echo "The test VM process exited during startup." >&2; exit 1
fi

require_console=0
if [[ $mode != backend ]]; then
  require_console=1
fi

guest /bin/bash -ec '
  export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
  if [[ $1 == 1 ]]; then
    for ((i=0; i<30; i++)); do
      [[ $(stat -f %Su /dev/console) == "$(id -un)" ]] && break
      sleep 1
    done
    [[ $(stat -f %Su /dev/console) == "$(id -un)" ]] || { echo "Guest console login required." >&2; exit 2; }
  fi
  sw_vers -productVersion
  xcrun --sdk macosx --show-sdk-version
  if [[ $2 != image ]]; then cargo --version; rustc --version; fi
' bash "$require_console" "$mode"

[[ $mode != preflight ]] || exit 0

cd "$root"
if [[ $mode == image ]]; then
  required_inputs=(Scripts/verify-image.sh)
elif [[ $mode != backend ]]; then
  required_inputs=(Cargo.toml Cargo.lock src Scripts/bundle.sh resources/Info.plist resources/ejs)
else
  required_inputs=(Cargo.toml Cargo.lock src)
fi
for input in "${required_inputs[@]}"; do
  [[ -e $input ]] || { echo "Missing application build input: $input" >&2; exit 2; }
done

guest /bin/bash -ec '
  if pgrep -x xcodebuild >/dev/null || pgrep -x cargo >/dev/null; then
    echo "A build is already using this guest." >&2; exit 2
  fi
'

workdir=$(guest mktemp -d /tmp/yt-rust.XXXXXXXX)
[[ $workdir =~ ^/tmp/yt-rust\.[[:alnum:]]{8}$ ]] || {
  echo "Unexpected guest workdir." >&2
  exit 1
}
run_dir=$workdir
out="$root/.build/vm-selftest/${run_dir##*/}"
mkdir -p "$out"

if [[ $mode == image ]]; then
  "$TART" exec -i "$vm" /bin/sh -c 'cat > "$1/release.dmg"' sh "$run_dir" < "$image"
  inputs=(Scripts/verify-image.sh)
else
  inputs=(Cargo.toml Cargo.lock src)
  for path in Scripts .cargo/config.toml build.rs rust-toolchain.toml resources tests fixtures; do
    [[ ! -e $path ]] || inputs+=("$path")
  done
fi
COPYFILE_DISABLE=1 tar --exclude='.DS_Store' -cf - "${inputs[@]}" | "$TART" exec -i "$vm" tar -xf - -C "$run_dir"

if [[ $mode == player-smoke ]]; then
  # Only the temporary guest checkout gets a probe entry point.
  guest cp "$run_dir/Scripts/probes/player-smoke.rs" "$run_dir/src/main.rs"
fi
status=0
if [[ $mode == image ]]; then
  guest /bin/bash "$run_dir/Scripts/verify-image.sh" "$run_dir/release.dmg" "$run_dir/results" || status=$?
elif [[ $mode == backend ]]; then
  guest /bin/bash -ec '
    set -o pipefail
    cd "$1"
    mkdir -p results
    export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
    export CARGO_TARGET_DIR="$HOME/Library/Caches/yt-rust/target"
    # Archives preserve mtimes. Rebuild the local crate even when a different
    # checkout last wrote a newer test executable to this shared target directory.
    cargo clean --package yt-rust
    cargo test --locked 2>&1 | tee results/build.log
  ' bash "$run_dir" || status=$?
else
  guest /bin/bash -ec '
    set -o pipefail
    cd "$1"
    mkdir -p results
    export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
    export CARGO_TARGET_DIR="$HOME/Library/Caches/yt-rust/target"
    # Archives preserve mtimes. Rebuild the local crate even when a different
    # checkout last wrote a newer test executable to this shared target directory.
    cargo clean --package yt-rust
    cargo test --locked 2>&1 | tee results/build.log
    ./Scripts/bundle.sh "$PWD/YtRust.app" 2>&1 | tee -a results/build.log
    launch_args=(-n -W --env YTRUST_SELFTEST="$PWD/results" --env YTRUST_SELFTEST_APPEARANCE="$3")
    if [[ $2 == oauth ]]; then
      /usr/bin/python3 Scripts/probes/oauth-browser.py >results/browser.log 2>&1 &
      provider=$!
      trap "kill $provider 2>/dev/null || true" EXIT
      for ((i=0; i<100; i++)); do
        [[ -f browser-client.json ]] && break
        kill -0 "$provider" || exit 1
        sleep 0.1
      done
      [[ -f browser-client.json ]] || { echo "OAuth test provider did not start" >&2; exit 1; }
      launch_args+=(--env YTRUST_SELFTEST_SCENARIO=oauth --env YTRUST_GOOGLE_CREDENTIALS_FILE="$PWD/browser-client.json")
    fi
    open "${launch_args[@]}" \
      --stdout "$PWD/results/app.log" --stderr "$PWD/results/app.log" \
      "$PWD/YtRust.app" --args -ApplePersistenceIgnoreState YES -yt-rust.libraryCollapsed NO &
    launch=$!
    for ((i=0; i<900; i++)); do
      if [[ -f results/capture.request ]]; then
        read -r wid filename < results/capture.request
        rm results/capture.request
        if [[ $wid =~ ^[0-9]+$ && $filename =~ ^[a-zA-Z0-9_-]+[.]png$ ]]; then
          screencapture -x -o -l"$wid" results/capture.tmp.png && mv results/capture.tmp.png "results/$filename"
        fi
      fi
      if ! kill -0 "$launch" 2>/dev/null; then wait "$launch"; exit; fi
      sleep 0.2
    done
    pkill -f "^(/private)?$PWD/YtRust[.]app/Contents/MacOS/" || true
    echo "Foreground self-test timed out." >&2
    exit 1
  ' bash "$run_dir" "$mode" "$appearance" || status=$?
fi

collect_and_clean
reported=1
echo "Results: $out"
(( status == 0 )) || exit "$status"

if [[ $mode == oauth ]]; then
  [[ -s $out/browser.log ]] || { echo "Missing guest browser request log" >&2; exit 1; }
fi
if [[ $mode == image ]]; then
  [[ -s $out/verify.log && -s $out/release.png ]] || { echo "Missing release launch evidence" >&2; exit 1; }
  exit 0
fi
if [[ $mode == backend ]]; then
  [[ -s $out/build.log ]] || { echo "Missing backend build log" >&2; exit 1; }
  exit 0
fi

[[ -f $out/result.txt ]] || { echo "Missing result.txt" >&2; exit 1; }
cat "$out/result.txt"
awk '
  /^(fail|skip) / { bad = 1 }
  /^RESULT / { summaries++ }
  END { exit !(summaries == 1 && !bad && $0 ~ /^RESULT pass=[1-9][0-9]* fail=0 skip=0$/) }
' "$out/result.txt"
