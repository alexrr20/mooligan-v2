#!/bin/sh
# Build "target/bundle/Scroll Rack.app" for this Mac's processor. Set
# SCROLLRACK_SERVER to build in another account server.
#
# The app is only signed ad hoc, which is enough to run it on this Mac. To give
# it to others it still has to be signed with a Developer ID and notarized.
set -eu
cd "$(dirname "$0")/.."

SCROLLRACK_SERVER="${SCROLLRACK_SERVER:-https://api.scrollrack.dev}"
# The oldest macOS that GPUI's shaders are built for.
MACOSX_DEPLOYMENT_TARGET=12.0
export SCROLLRACK_SERVER MACOSX_DEPLOYMENT_TARGET

cargo build --release --locked -p scrollrack-desktop --target-dir target
version=$(cargo pkgid -p scrollrack-desktop | sed 's/.*[#@]//')

out=target/bundle
app="$out/Scroll Rack.app"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/scrollrack-desktop "$app/Contents/MacOS/"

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
