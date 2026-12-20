#!/bin/sh
set -eu

interpreter=$1
rpc_fixture=$2
native_cli=$3

# Resolve test helpers locally and the SDK only from the installed wheel.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
touch "$scratch/ty.toml"
prefix=$("$interpreter" -I -c 'import sys; print(sys.prefix)')
uv run --isolated --locked --only-group dev ty check --project "$scratch" \
    --extra-search-path "$PWD/tests/rust" \
    --python "$prefix" --error unused-ignore-comment tests/rust/consumer.py

for check in tests/rust/check_*.py; do
    case "$check" in
        */check_binding.py) "$interpreter" -I "$check" "$rpc_fixture" "$native_cli" ;;
        *_cli.py) "$interpreter" -I "$check" "$native_cli" ;;
        *) "$interpreter" -I "$check" ;;
    esac
done
