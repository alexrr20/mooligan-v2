#!/bin/sh
# Run the account server's tests, those that need Postgres included, against
# a throwaway container. Arguments go to the test binaries, e.g. a test name.
set -eu
cd "$(dirname "$0")/.."

container=$(docker run --rm -d -e POSTGRES_PASSWORD=test -p 127.0.0.1::5432 \
    --tmpfs /var/lib/postgresql/data postgres:17-alpine \
    -c fsync=off -c max_connections=500)
trap 'docker rm -f "$container" >/dev/null' EXIT
trap 'exit 130' INT TERM

port=$(docker port "$container" 5432/tcp | head -n 1 | sed 's/.*://')
# Over TCP: while it sets itself up, Postgres only listens on its socket.
tries=0
until docker exec "$container" pg_isready -q -h 127.0.0.1 -U postgres; do
    tries=$((tries + 1))
    if [ "$tries" -ge 60 ]; then
        echo "Postgres didn't start" >&2
        exit 1
    fi
    sleep 0.5
done

TEST_DATABASE_URL="postgres://postgres:test@127.0.0.1:$port/postgres" \
    cargo test -p scrollrack-server -- --include-ignored "$@"
