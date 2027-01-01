#!/bin/sh
# Build "target/bundle/Scroll Rack.app" for this Mac's processor, or for both
# kinds with --universal. Set SCROLLRACK_SERVER to build in another account
# server.
#
# The app is only signed ad hoc, which is enough to run it on this Mac. What's
# given to others is made by tools/package.sh.
set -eu
cd "$(dirname "$0")/.."

case "${1:-}" in
    "") targets="" ;;
    --universal) targets="aarch64-apple-darwin x86_64-apple-darwin" ;;
    *)
        echo "usage: $0 [--universal]" >&2
        exit 2
        ;;
esac

SCROLLRACK_SERVER="${SCROLLRACK_SERVER:-https://api.scrollrack.dev}"
# The oldest macOS that GPUI's shaders are built for.
MACOSX_DEPLOYMENT_TARGET=12.0
export SCROLLRACK_SERVER MACOSX_DEPLOYMENT_TARGET

binaries=
for target in $targets; do
    cargo build --release --locked -p scrollrack-desktop --target-dir target --target "$target"
    binaries="$binaries target/$target/release/scrollrack-desktop"
done
if [ -z "$targets" ]; then
    cargo build --release --locked -p scrollrack-desktop --target-dir target
    binaries=target/release/scrollrack-desktop
fi
version=$(cargo pkgid -p scrollrack-desktop | sed 's/.*[#@]//')

out=target/bundle
app="$out/Scroll Rack.app"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# Joins them; one alone is only copied. The paths have no spaces.
# shellcheck disable=SC2086
lipo -create $binaries -output "$app/Contents/MacOS/scrollrack-desktop"

plist="$app/Contents/Info.plist"
sed -e "s/>VERSION</>$version</" -e "s/>MIN_MACOS</>$MACOSX_DEPLOYMENT_TARGET</" \
    packaging/macos/Info.plist >"$plist"
plutil -lint -s "$plist"

icons="$out/AppIcon.iconset"
mkdir "$icons"
sips -s format png packaging/macos/icon.svg --out "$out/icon.png" >/dev/null
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z $size $size "$out/icon.png" --out "$icons/icon_${size}x$size.png" >/dev/null
    sips -z $double $double "$out/icon.png" --out "$icons/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/AppIcon.icns"
rm -r "$icons" "$out/icon.png"

codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "built $app ($version, $SCROLLRACK_SERVER)"
