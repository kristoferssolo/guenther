# syntax=docker/dockerfile:1.7

FROM rust:1.100.0-slim-trixie AS builder-rs
ARG RUST_FEATURES=""
WORKDIR /app

RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    apt-get update -y \
    && apt-get install -y --no-install-recommends mold

# Offline sqlx keeps the builder free of a database and of `sqlx-cli`; the query
# cache in `.sqlx` is regenerated with `cargo sqlx prepare`.
ENV CARGO_INCREMENTAL=1 \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    RUSTFLAGS="-C link-arg=-fuse-ld=mold" \
    SQLX_OFFLINE=true

COPY Cargo.toml Cargo.lock ./
COPY .sqlx ./.sqlx
COPY migrations ./migrations
COPY src ./src
COPY crates ./crates

# The target directory preserves incremental state and compiled dependencies,
# while the Cargo mounts preserve downloaded dependencies. Nothing here survives
# into the image, so copy the binaries out before committing the layer.
# `import-chat` imports chat exports into the bot's data volume.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/app/target,sharing=locked \
    cargo build --locked --release --bin guenther --bin import-chat ${RUST_FEATURES} \
    && cp target/release/guenther target/release/import-chat /app/


FROM debian:trixie-slim AS runtime

RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    apt-get update -y\
    && apt-get install -y --no-install-recommends ca-certificates ffmpeg \
    && useradd -mu 1001 guenther \
    && install -d -o guenther -g guenther /app/data

WORKDIR /app
COPY --from=builder-rs /app/guenther /app/import-chat /usr/local/bin/
USER guenther
EXPOSE 8080
CMD ["/usr/local/bin/guenther"]
