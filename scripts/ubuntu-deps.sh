#!/usr/bin/env bash
# Installs what building Shōkai needs on Ubuntu 24.04 or newer, x86-64: Clang, the development
# packages, and the pinned Blood compiler, wgpu-native and DuckDB, which Ubuntu doesn't package.
# Those three go to /usr/local. Run it as root:
#   sudo scripts/ubuntu-deps.sh
# Then build with BLOOD_CC=clang-19 scripts/build-release.sh.
set -euo pipefail

# The versions packaging/nix/blood.nix has. Change them, and the sums, together.
blood=0.0.19
blood_sum=1ed9c1a22f26a5de04901a0cd2ac4e5dc86fc74dc1151231d30cc01f88a1b9c8
wgpu=29.0.1.1
wgpu_sum=95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a
duckdb=1.5.5
duckdb_sum=1fb8ce388157d84a25abe685a8a2520bf00c00321821968e4bb398fd766e7abb

[ "$(uname -m)" = x86_64 ] || { echo "Shōkai has only been built on x86-64" >&2; exit 1; }

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y ca-certificates curl unzip xz-utils patchelf binutils \
  clang-19 lld-19 llvm-19 \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libxcb-randr0-dev \
  libfontconfig-dev libfreetype-dev libharfbuzz-dev libdbus-1-dev libssl-dev libsqlite3-dev

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
get() {
  curl -fsSL --retry 3 -o "$1" "$3"
  echo "$2  $1" | sha256sum -c -
}

get wgpu.zip $wgpu_sum "https://github.com/gfx-rs/wgpu-native/releases/download/v$wgpu/wgpu-linux-x86_64-release.zip"
unzip -q wgpu.zip -d wgpu
cp -r wgpu/include/. /usr/local/include/
install -m644 wgpu/lib/libwgpu_native.so /usr/local/lib/

get duckdb.zip $duckdb_sum "https://github.com/duckdb/duckdb/releases/download/v$duckdb/libduckdb-linux-amd64.zip"
unzip -q duckdb.zip -d duckdb
install -m644 duckdb/duckdb.h /usr/local/include/
install -m644 duckdb/libduckdb.so /usr/local/lib/
ldconfig

# The compiler finds its standard library beside itself, so the release stays in one piece.
get blood.tar.gz $blood_sum "https://github.com/anomalyco/blood/releases/download/v$blood/blood-$blood-linux-x86_64.tar.gz"
rm -rf "/usr/local/lib/blood-$blood"
mkdir -p "/usr/local/lib/blood-$blood"
tar -xzf blood.tar.gz -C "/usr/local/lib/blood-$blood" --no-same-owner
ln -sf "/usr/local/lib/blood-$blood/blood" /usr/local/bin/blood
blood -V
