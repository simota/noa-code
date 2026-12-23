#!/bin/sh
set -eu

repo_dir=$(CDPATH= cd -P "$(dirname "$0")/../.." && pwd -P)
work_dir=$(mktemp -d)
trap 'rm -rf "$work_dir"' EXIT

cd "$work_dir"
"$repo_dir/scripts/install.sh" --root "install root"
"./install root/bin/noa-code" --version
"./install root/bin/noa-code" exec --help >/dev/null
