#!/bin/sh
# Package the desktop app for the system this runs on, with Velopack: what
# people install, and what installed apps update themselves from. See
# "Releasing the app" in docs/DEPLOYING.md.
#
#   tools/package.sh             Into target/releases. An older version that's
#                                there already gets a small update to this one.
#   tools/package.sh --release   Only this version, with the update from the
#                                latest one on GitHub. For CI.
#   tools/package.sh --this-mac  Only for this Mac's processor. Quicker, to
#                                rehearse.
#   tools/package.sh --vpk       Install the `vpk` tool this needs. Takes the
#                                .NET SDK.
#
# Set VPK to use another `vpk`, and SCROLLRACK_SERVER to build in another account
# server.
set -eu
cd "$(dirname "$0")/.."

# Never change it: apps only update to packages with the same one. And never
# `scrollrack`: on Windows, uninstalling deletes %LOCALAPPDATA%\<id>, and
# everyone's decks are in %LOCALAPPDATA%\scrollrack.
id=dev.scrollrack.desktop
title="Scroll Rack"
repo=https://github.com/alexrr20/scrollrack
out=target/releases

# The tool has to be of the same version as the crate in the app.
velopack=$(sed -n 's/^velopack = .*"=\([0-9.]*\)".*/\1/p' Cargo.toml)

release= universal=--universal
case "${1:-}" in
    "") ;;
    --release) release=1 ;;
    --this-mac) universal= ;;
    --vpk) exec dotnet tool install --global vpk --version "$velopack" ;;
    *)
        echo "usage: $0 [--release | --this-mac | --vpk]" >&2
        exit 2
        ;;
esac

# Where .NET puts its tools isn't always in the PATH.
vpk="${VPK:-$(command -v vpk || echo "$HOME/.dotnet/tools/vpk")}"
case "$("$vpk" --help 2>/dev/null || true)" in
    *"$velopack"*) ;;
    *)
        echo "this needs vpk $velopack: run $0 --vpk" >&2
        exit 1
        ;;
esac

SCROLLRACK_SERVER="${SCROLLRACK_SERVER:-https://api.scrollrack.dev}"
export SCROLLRACK_SERVER
version=$(cargo pkgid -p scrollrack-desktop | sed 's/.*[#@]//')

# The app's folder, the program in it, and what's special about the system.
app=target/package
rm -rf "$app"
mkdir -p "$app"
case "$(uname -s)" in
    Darwin)
        channel=osx
        # The ad hoc signature is another one with every version, and the
        # keychain would ask for a password after each update.
        SCROLLRACK_TOKEN_STORE=file
        export SCROLLRACK_TOKEN_STORE
        tools/bundle-macos.sh $universal
        app="target/bundle/$title.app"
        program=scrollrack-desktop
        # Velopack adds its updater to the app, so it has to sign it again. It
        # would also make an installer, which takes a paid certificate.
        set -- --signAppIdentity - --noInst
        ;;
    Linux)
        channel=linux
        cargo build --release --locked -p scrollrack-desktop --target-dir target
        program=scrollrack-desktop
        cp "target/release/$program" "$app/"
        set -- --icon packaging/linux/icon.png --categories Game
        ;;
    MINGW* | MSYS*)
        channel=win
        cargo build --release --locked -p scrollrack-desktop --target-dir target
        program="$title.exe"
        cp target/release/scrollrack-desktop.exe "$app/$program"
        # The installer is enough.
        set -- --icon packaging/windows/icon.ico --runtime win-x64 --noPortable
        ;;
    *)
        echo "can't package for $(uname -s)" >&2
        exit 1
        ;;
esac

if [ "$release" ]; then
    rm -rf "$out"
    mkdir -p "$out"
    # Without a token, GitHub limits how much CI may ask.
    if [ "${GH_TOKEN:-}" ]; then
        VPK_TOKEN="$GH_TOKEN"
        export VPK_TOKEN
    fi
    # Finds nothing for the first release, which is fine.
    "$vpk" download github --repoUrl "$repo" --channel "$channel" --outputDir "$out"
fi
mkdir -p "$out"
before=$(cd "$out" && ls -- *-full.nupkg 2>/dev/null || true)

"$vpk" pack --packId "$id" --packTitle "$title" --packAuthors "$title" \
    --packVersion "$version" --packDir "$app" --mainExe "$program" \
    --channel "$channel" --outputDir "$out" "$@"

# For tools from before Velopack, and for its own uploads.
rm -f "$out"/RELEASES* "$out"/assets.*.json
if [ "$release" ]; then
    # It's in its own release already.
    for file in $before; do
        rm -f "$out/$file"
    done
fi
echo "packaged $title $version in $out ($SCROLLRACK_SERVER)"
ls -lh "$out"
