#!/usr/bin/env bash
# Builds the release binary: build-release.sh [OUT] [more blood build options, such as --opt 3].
# Needs the flake's dev shell, or a `blood` on PATH and BLOOD_CC.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-dist/shokai}
[ $# -gt 0 ] && shift
mkdir -p "$(dirname "$out")"
# Optimised for size: an eighth smaller than -O3 and as fast in use. `--opt z` is smaller still, but
# takes a third longer over what servers send.
opt=(--opt s)
for a in "$@"; do case $a in --opt | --opt=*) opt=() ;; esac; done
blood build shokai.main --release "${opt[@]}" -o "$out" "$@"
printf '%s  %s bytes\n' "$out" "$(stat -c %s "$out" 2>/dev/null || stat -f %z "$out")"
