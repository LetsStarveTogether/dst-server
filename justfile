default:
    @just --list

sync:
    uv sync --all-groups
    uv run prek install

fmt:
    cargo fmt --all
    cargo fmt --manifest-path tests/consumer/Cargo.toml
    uv run --locked ruff format .
    uv run --locked rumdl fmt .

lint: fmt
    uv run --locked ruff check --fix .
    uv run --locked rumdl check --fix .

tc: lint _types

_types:
    cargo clippy --locked --workspace --all-targets -- -D warnings
    sh tests/consumer/check.sh
    uv run --locked --only-group dev ty check python

check: _types
    uv lock --check
    cargo fmt --all -- --check
    uv run --locked --only-group dev ruff format --check .
    uv run --locked --only-group dev ruff check --no-fix .
    uv run --locked --only-group dev rumdl check .

ci: check (_test-core "ci") _wheel

_test-core profile="default":
    cargo nextest run --locked -p dst-server -p dst-worldgen -p dst-assets --all-targets --profile {{quote(profile)}}
    cargo build --locked -p dst-server --bin dst-server --example rpc_fixture
    uv run --locked --only-group dev pytest

test: tc _test-core
    uv sync --locked --all-groups --reinstall-package dst-server
    uv run --locked --no-sync sh tests/rust/run_sdk_checks.sh python "$PWD/target/debug/examples/rpc_fixture" "$PWD/target/debug/dst-server"

build: tc _test-core _wheel

_wheel:
    #!/bin/sh
    set -eu
    uv build --clear --out-dir dist --no-create-gitignore --no-sources -C 'maturin.build-args=--locked --compatibility linux'
    venv=$(mktemp -d)
    trap 'rm -rf "$venv"' EXIT
    uv venv "$venv"
    uv pip install --python "$venv/bin/python" --no-deps dist/dst_server-*.whl
    sh tests/rust/run_sdk_checks.sh "$venv/bin/python" "$PWD/target/debug/examples/rpc_fixture" "$PWD/target/debug/dst-server"
    uv run --locked --only-group dev python tools/build_manifest.py \
        --output "$venv/build-manifest.json" \
        --binary target/debug/dst-server --artifact dist/*.whl --artifact dist/*.tar.gz

# Verify the packaged wheel and repository hooks.
verify: build
    uv run --locked prek run --all-files --show-diff-on-failure --skip just-check

clean:
    fd -I -t d -F __pycache__ -x rm -rf
    rm -rf dist/
    uv run ruff clean
    uv run rumdl clean
