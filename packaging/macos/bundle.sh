#!/bin/bash
# Makes "AI Graph.app" from a built binary and signs it ad hoc (no Apple account).
# Usage: packaging/macos/bundle.sh <binary> <output folder> [zip file]
set -euo pipefail

binary=$1
out=$2
zip=${3:-}
here=$(cd "$(dirname "$0")" && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/../../Cargo.toml" | head -n 1)
[[ -n "$version" ]] || { echo "no version in Cargo.toml" >&2; exit 1; }

app="$out/AI Graph.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/ai-graph"
chmod 755 "$app/Contents/MacOS/ai-graph"
sed "s/@VERSION@/$version/" "$here/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/AppIcon.iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size "$here/icon.png" --out "$work/AppIcon.iconset/icon_${size}x${size}.png" > /dev/null
  sips -z $((size * 2)) $((size * 2)) "$here/icon.png" --out "$work/AppIcon.iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$work/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"

# Last: the signature covers everything in the bundle. Without one for the whole bundle, macOS
# calls a downloaded app damaged.
codesign --force --sign - "$app"
codesign --verify --strict --verbose=2 "$app"

if [[ -n "$zip" ]]; then
  rm -f "$zip"
  ditto -c -k --keepParent "$app" "$zip"
fi
echo "$app ($version)"
