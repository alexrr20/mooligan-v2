#!/bin/sh
# Install Scroll Rack on a Mac:
#
#   curl -fsSL https://raw.githubusercontent.com/alexrr20/scrollrack/main/tools/install-macos.sh | sh
#
# It gets the latest release. macOS asks about apps that a browser downloaded,
# as Scroll Rack has no certificate from Apple; it doesn't about this.
#
# If it's installed already, only the app is replaced. Your decks and settings
# are kept elsewhere (~/Library/Application Support/Scroll Rack), and this
# doesn't touch them.
set -eu

name="Scroll Rack.app"
# Another address, to rehearse a release.
zip="${SCROLLRACK_ZIP:-https://github.com/alexrr20/scrollrack/releases/latest/download/dev.scrollrack.desktop-osx-Portable.zip}"

fail() {
    echo "$1" >&2
    exit 1
}

# In a function, so that nothing runs unless all of this arrived.
main() {
    [ "$(uname -s)" = Darwin ] || fail "This is only for macOS."
    [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 12 ] ||
        fail "Scroll Rack needs macOS 12 or newer."
    if pgrep -qf "/$name/Contents/MacOS/"; then
        fail "Scroll Rack is open. Quit it, then run this again."
    fi

    # Where it is already, if that's possible.
    dir=/Applications
    own="$HOME/Applications"
    if [ ! -w "$dir" ] || { [ -e "$own/$name" ] && [ ! -e "$dir/$name" ]; }; then
        dir="$own"
        mkdir -p "$dir"
    fi

    # Next to where it goes, so that moving it there takes no time.
    temp=$(mktemp -d "$dir/.scrollrack.XXXXXX")
    trap 'rm -rf "$temp"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading Scroll Rack…"
    curl -fL --progress-bar "$zip" -o "$temp/app.zip" || fail "Couldn't download it."
    mkdir "$temp/new"
    ditto -x -k "$temp/app.zip" "$temp/new" || fail "Couldn't unpack it."
    codesign --verify --deep --strict "$temp/new/$name" || fail "The download is damaged."

    if [ -e "$dir/$name" ]; then
        mv "$dir/$name" "$temp/old.app"
    fi
    if ! mv "$temp/new/$name" "$dir/$name"; then
        [ ! -e "$temp/old.app" ] || mv "$temp/old.app" "$dir/$name"
        fail "Couldn't put it into $dir."
    fi
    echo "Scroll Rack is in $dir. It keeps itself up to date from now on."
}

main
