#!/bin/bash
# Build the yt-rust binary and assemble a macOS .app bundle at <absolute-output.app>.
# Usage: Scripts/bundle.sh [--release] <absolute-output.app>
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

usage() {
  echo "Usage: $0 [--release] <absolute-output.app>" >&2
  exit 2
}

profile=debug
out=""
while (($# > 0)); do
  case "$1" in
    --release)
      profile=release
      shift
      ;;
    -h|--help)
      usage
      ;;
    -*)
      echo "Unknown option: $1" >&2
      usage
      ;;
    *)
      [[ -z $out ]] || usage
      out=$1
      shift
      ;;
  esac
done

[[ -n $out ]] || usage
[[ $out == /* ]] || { echo "Output path must be absolute: $out" >&2; exit 2; }
[[ $out != */ ]] || { echo "Output path must not have a trailing slash: $out" >&2; exit 2; }
case "$out" in
  */../*|*/./*|*/..|*/.)
    echo "Output path must not contain '.' or '..' segments: $out" >&2
    exit 2
    ;;
esac
[[ $out == *.app ]] || { echo "Output path must end in .app: $out" >&2; exit 2; }
app_name=$(basename "$out")
[[ $app_name != .app && -n ${app_name%.app} ]] || {
  echo "Output bundle must have a non-empty name before .app: $out" >&2
  exit 2
}

root=$(cd "$(dirname "$0")/.." && pwd)
plist="$root/resources/Info.plist"
for required in "$root/Cargo.toml" "$root/Cargo.lock" "$plist"; do
  [[ -e $required ]] || { echo "Missing required bundle input: $required" >&2; exit 2; }
done

plutil -lint "$plist" >/dev/null
bundle_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist" 2>/dev/null || true)
exec_name=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist" 2>/dev/null || true)
[[ -n $bundle_id ]] || { echo "Info.plist missing CFBundleIdentifier: $plist" >&2; exit 2; }
[[ -n $exec_name ]] || { echo "Info.plist missing CFBundleExecutable: $plist" >&2; exit 2; }

if [[ -L $out ]]; then
  echo "Refusing to write to symlink output path: $out" >&2
  exit 2
fi
if [[ -e $out ]]; then
  if [[ ! -d $out ]]; then
    echo "Refusing to overwrite non-directory output path: $out" >&2
    exit 2
  fi
  if [[ -e $out/Contents/Info.plist ]]; then
    existing_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$out/Contents/Info.plist" 2>/dev/null || true)
    if [[ $existing_id != "$bundle_id" ]]; then
      echo "Refusing to overwrite $out: existing CFBundleIdentifier '$existing_id' != '$bundle_id'" >&2
      exit 2
    fi
  elif [[ -n $(ls -A "$out" 2>/dev/null) ]]; then
    echo "Refusing to overwrite non-empty directory without Contents/Info.plist: $out" >&2
    exit 2
  fi
fi

# Resolve relative CARGO_TARGET_DIR against the caller's working directory before cd "$root".
if [[ -n ${CARGO_TARGET_DIR:-} ]]; then
  if [[ $CARGO_TARGET_DIR != /* ]]; then
    export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
  fi
  target_dir=${CARGO_TARGET_DIR%/}
else
  target_dir="$root/target"
fi

cd "$root"
cargo_args=(build --locked --bin yt-rust)
if [[ $profile == release ]]; then
  cargo_args+=(--release)
fi
cargo "${cargo_args[@]}"

bin_path="$target_dir/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}$profile/yt-rust"
[[ -x $bin_path ]] || {
  echo "Expected built binary not found or not executable: $bin_path" >&2
  exit 1
}

parent_dir=$(dirname "$out")
mkdir -p "$parent_dir"
stage=$(mktemp -d "$parent_dir/.ytrust-bundle.XXXXXXXX")
cleanup() {
  if [[ -d "$stage/previous" && ! -e "$out/Contents" ]]; then
    mv "$stage/previous" "$out/Contents" || { echo "Previous bundle contents saved at $stage/previous" >&2; return 1; }
  fi
  rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

stage_app="$stage/$app_name"
mkdir -p "$stage_app/Contents/MacOS" "$stage_app/Contents/Resources"
cp "$plist" "$stage_app/Contents/Info.plist"
chmod 644 "$stage_app/Contents/Info.plist"
printf 'APPL????' > "$stage_app/Contents/PkgInfo"
chmod 644 "$stage_app/Contents/PkgInfo"
cp "$bin_path" "$stage_app/Contents/MacOS/$exec_name"
chmod 755 "$stage_app/Contents/MacOS/$exec_name"

for entry in "$root/resources/"*; do
  [[ -e $entry ]] || continue
  base=$(basename "$entry")
  # ejs is compiled into the binary
  [[ $base == "Info.plist" || $base == ".DS_Store" || $base == "ejs" ]] && continue
  ditto "$entry" "$stage_app/Contents/Resources/$base"
done

# an ad-hoc signature changes with every build, so Keychain asks for the password again after each one
identity=${YTRUST_CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk '/"Apple Development: / && !seen++ { print $2 }')}
if [[ -z $identity ]]; then
  echo "No Apple Development certificate found. Signing ad hoc, so Keychain will ask for access after each rebuild." >&2
  identity=-
fi
codesign --force --sign "$identity" --timestamp=none "$stage_app"
codesign --verify --strict --deep "$stage_app"

# Both renames stay on the destination filesystem. All copying and signing is complete.
if [[ -d $out ]]; then
  if [[ -e $out/Contents ]]; then
    mv "$out/Contents" "$stage/previous"
  fi
  mv "$stage_app/Contents" "$out/Contents"
else
  mv "$stage_app" "$out"
fi
echo "Bundled $out ($bundle_id, $profile)"
