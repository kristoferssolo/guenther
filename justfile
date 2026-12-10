export RUSTC_WRAPPER :=  env("RUSTC_WRAPPER", "sccache")
export RUST_LOG := env("RUST_LOG", "warn")

set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

alias b := build
alias c := check
alias d := docs
alias f := fmt
alias m := migrate
alias r := run
alias t := test

[group("build")]
build:
    cargo build

[group("build")]
build-release:
    cargo build --release

[group("build")]
build-all:
    cargo build --workspace --release --all-features

# Run all checks with every feature enabled
[group("dev")]
check: fmt-check lint clippy docs test

# Run the development server
[group("run")]
run:
    bacon run-long

# Run with voice line capture enabled
[group("run")]
run-capture:
    cargo run --no-default-features --features voice-line-capture --release

# sleek reads stdin when invoked without arguments
sqlx_fmt := 'sqrub --quiet --min-hashes 1 --formatter sleek src crates tests'

# The second SQL pass restores indentation after rustfmt.
# Format Rust, inline SQL, and web and config files; if SQL changes, run `just prepare` and commit .sqlx
[group("dev")]
fmt:
    {{ sqlx_fmt }}
    cargo fmt --all
    {{ sqlx_fmt }}
    oxfmt --write

# Check Rust, inline SQL, and web and config file formatting
[group("dev")]
fmt-check:
    cargo fmt --all -- --check
    {{ sqlx_fmt }} --check
    oxfmt --check

# Lint the Mini App JavaScript
[group("dev")]
lint:
    oxlint --deny-warnings

# Run clippy
[group("dev")]
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Build documentation
[group("dev")]
docs:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features

[group("dev")]
docs-default:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# Run tests with nextest
[group("dev")]
test:
    cargo nextest run --workspace --all-features

[group("dev")]
test-default:
    cargo nextest run --workspace


# Run the full pre-commit workflow
ci: fmt prepare check

# Clean build artifacts
[group("dev")]
clean:
    cargo clean

# mise builds cargo tools outside the checkout, where rust-toolchain.toml does not apply,
# so RUSTUP_TOOLCHAIN passes the repository toolchain to them.
# Install the Rust toolchain from rust-toolchain.toml and the pinned tools from mise.toml
[group("dev")]
setup:
    rustup toolchain install
    toolchain="$(rustup show active-toolchain)"; RUSTUP_TOOLCHAIN="${toolchain%% *}" mise install

[group("dev")]
bingo-card-preview:
    cargo nextest run -p guenther-bingo bingo_card_preview --run-ignored only --no-capture
    @echo "Wrote target/bingo-card-preview.png"

[group("dev")]
wrapped-album-preview:
    cargo nextest run -p guenther-wrapped wrapped_album_preview --run-ignored only --no-capture
    @echo "Wrote target/wrapped-album-*.png"

[group("services")]
cobalt-up:
    podman run --rm -p 9000:9000 -e API_URL=http://127.0.0.1:9000/ ghcr.io/imputnet/cobalt:11

[group("container")]
podman-build:
    podman build --tag guenther:local .

# Apply pending migrations to DATABASE_URL
[group("db")]
migrate:
    cargo sqlx migrate run

# Regenerate the offline SQLx query cache (.sqlx)
[group("db")]
prepare: migrate
    cargo sqlx prepare --workspace -- --all-targets --all-features

# Import a Telegram Desktop JSON chat export into chat_messages
[group("db")]
import-chat path *flags:
    cargo run --bin import-chat -- {{ quote(path) }} {{ flags }}
