#!/usr/bin/env bash
# Build a standalone Linux/WSL experimental report engine; never accesses DK data.
set -euo pipefail
if [[ $# != 2 ]]; then echo 'usage: build.sh TOOLCHAIN_CHECKOUT EXISTING_OUTPUT_DIRECTORY' >&2; exit 2; fi
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$1" && pwd)
out=$(cd "$2" && pwd)/dk-unravel-report
[[ ! -e "$out" && ! -L "$out" ]] || { echo 'refusing to overwrite engine' >&2; exit 2; }
cd "$root"
[[ -f editors/toolchain.sh && ! -e rattle/build/zed-unravel/toolchain-root ]] || { echo 'use a dedicated toolchain checkout, not an editor redirect' >&2; exit 2; }
[[ $(sha256sum rattle/build/unravel | cut -d' ' -f1) == b10f8e73994594e533583f625048d922e3dd84b7969bcd74a06f2f71b6aff889 ]] || { echo 'unreviewed compiler' >&2; exit 2; }
source editors/toolchain.sh
./unravel build --unproved --threads 2 --crate-name app --output "$out" "${libraries[@]}" "app=$here/main.u,core,std"
sha256sum "$out"
