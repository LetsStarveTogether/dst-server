#!/bin/sh
set -eu

# Resolve the independent crate against the SDK's pinned dependencies.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp Cargo.lock "$scratch/"
export CARGO_RESOLVER_LOCKFILE_PATH="$scratch/Cargo.lock"

cargo fmt --manifest-path tests/consumer/Cargo.toml -- --check
cargo clippy --manifest-path tests/consumer/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" \
    --offline --no-deps -- -D warnings
