#!/bin/sh
# Builds Shōkai.app from a release build, the same way the release workflow
# does. A bare binary double-clicked in Finder opens a Terminal window; only a
# bundle is a real macOS app, with a Dock icon, a name and notifications.
#
#   scripts/bundle-macos.sh          builds dist/Shōkai.app
#   scripts/bundle-macos.sh --open   and launches it
#   SHOKAI_SIGN_IDENTITY="My Cert" scripts/bundle-macos.sh   signs with that identity
#
# It never touches /Applications; drag the bundle there yourself if you want.
set -eu
cd "$(dirname "$0")/.."

cargo build --release

version=$(grep -m1 '^version' Cargo.toml | cut -d '"' -f 2)
app="dist/Shōkai.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/shokai "$app/Contents/MacOS/shokai"
cp packaging/macos/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
sed "s/VERSION/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
# Signed with SHOKAI_SIGN_IDENTITY when set, else ad-hoc. Ad-hoc is enough
# to launch, but every build is a new app to the Keychain, so a password
# access prompt comes back after each rebuild. A stable identity, even a
# self-signed one made in Keychain Access, lets "Always Allow" stick.
codesign --force --deep --sign "${SHOKAI_SIGN_IDENTITY:--}" "$app"
echo "Built $app ($version)"

if [ "${1:-}" = "--open" ]; then
  open "$app"
fi
