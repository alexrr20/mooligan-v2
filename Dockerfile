# The account server (crates/server). Nothing in it is particular to a host:
# it listens on $PORT and keeps everything in Postgres.
#
#   docker build -t mooligan-server .
#
# Settings are described in crates/server/src/config.rs.

FROM rust:1-slim-trixie AS build
ARG TARGETPLATFORM
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/protocol crates/protocol
COPY crates/server crates/server
# Cargo wants to see every member of the workspace, but only builds what the
# server uses. The others are just their manifests and empty sources, so the
# image never compiles the desktop app, nor is rebuilt when it changes.
COPY crates/core/Cargo.toml crates/core/Cargo.toml
COPY crates/cli/Cargo.toml crates/cli/Cargo.toml
COPY crates/desktop/Cargo.toml crates/desktop/Cargo.toml
RUN for crate in core cli desktop; do \
        mkdir -p crates/$crate/src && touch crates/$crate/src/lib.rs crates/$crate/src/main.rs; \
    done
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=mooligan-server-$TARGETPLATFORM \
    CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked -p mooligan-server \
    && cp target/release/mooligan-server /mooligan-server

# glibc and nothing else, not even a shell. Runs as `nonroot`.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /mooligan-server /mooligan-server
ENV PORT=8787
EXPOSE 8787
ENTRYPOINT ["/mooligan-server"]
