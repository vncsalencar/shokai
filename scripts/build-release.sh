#!/usr/bin/env bash
# Builds the release binary: build-release.sh [OUT] [more blood build options, such as --opt z].
# Needs the flake's dev shell, or a `blood` on PATH and BLOOD_CC.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-dist/shokai}
[ $# -gt 0 ] && shift
mkdir -p "$(dirname "$out")"
# A build is already optimised (-O3) and stripped unless told otherwise; --release says so.
blood build shokai.main --release -o "$out" "$@"
printf '%s  %s bytes\n' "$out" "$(stat -c %s "$out" 2>/dev/null || stat -f %z "$out")"
