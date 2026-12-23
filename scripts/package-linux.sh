#!/usr/bin/env bash
# Builds a release and packs it for Linux: package-linux.sh NAME makes NAME.tar.xz in the current
# folder. Needs what scripts/ubuntu-deps.sh installs. Build it on the oldest Ubuntu that should
# run it: the binary asks for a glibc as new as the one it was built with.
set -euo pipefail
name=${1:?usage: package-linux.sh NAME}
here=$PWD
cd "$(dirname "$0")/.."
export BLOOD_CC=${BLOOD_CC:-clang-19}
# Blood builds for CPUs with AVX2 unless told otherwise, and the program wouldn't start on others.
export BLOOD_CPU=${BLOOD_CPU:-generic}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
scripts/build-release.sh "$work/shokai"

# Few distributions package these two, so they travel along. The rest every desktop already has.
mkdir "$work/lib"
cp /usr/local/lib/libwgpu_native.so /usr/local/lib/libduckdb.so "$work/lib/"
patchelf --set-rpath '$ORIGIN/lib' "$work/shokai"

cp packaging/linux/shokai.desktop packaging/linux/shokai.png LICENSE README.md "$work/"
cp packaging/THIRD-PARTY-LICENSES.md "$work/THIRD-PARTY-LICENSES.md"
tar -C "$work" --mode=go-w --owner=0 --group=0 -cJf "$here/$name.tar.xz" .
echo "$name.tar.xz  $(stat -c %s "$here/$name.tar.xz") bytes"
