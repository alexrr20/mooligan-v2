#!/bin/sh
# Run the desktop app, and rebuild and restart it whenever its code, icons or
# dependencies change. Arguments go to the app, e.g. tools/dev.sh --help.
# Needs watchexec: brew install watchexec
set -eu
cd "$(dirname "$0")/.."

exec watchexec --restart --stop-signal SIGTERM --debounce 300ms \
    --watch crates/desktop --watch crates/core --watch crates/foil --watch crates/protocol \
    --watch Cargo.toml --watch Cargo.lock \
    --exts rs,svg,png,toml,lock \
    -- cargo run -p scrollrack-desktop -- "$@"
