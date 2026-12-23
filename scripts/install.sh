#!/bin/sh
set -eu

if ! command -v cargo >/dev/null 2>&1; then
    echo "Install Rust 1.92 or newer with Cargo, then rerun this script." >&2
    exit 1
fi

repo_dir=$(CDPATH= cd -P "$(dirname "$0")/.." && pwd -P)
exec cargo install --locked --path "$repo_dir/bin/noa-code" "$@"
