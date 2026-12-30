#!/bin/bash
# Builds a universal (Apple Silicon + Intel) Afterimage.app signed with the "Afterimage Release" certificate and puts
# dist/Afterimage-<version>-macOS.dmg in ./dist. The same .dmg is what new users open and what the in-app updater
# downloads; the updater only installs apps signed with the same certificate as the copy that's running.
# Needs the certificate in the login keychain (override with SIGN_IDENTITY).
set -euo pipefail
cd "$(dirname "$0")"
VERSION="${1:-$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' Resources/Info.plist)}"
IDENTITY="${SIGN_IDENTITY:-Afterimage Release}"

security find-identity -p codesigning | grep -q "\"$IDENTITY\"" || { echo "Signing identity \"$IDENTITY\" not found in the keychain." >&2; exit 1; }

# Map the build folder to "." so no local paths (and so no username) end up in the binary.
FLAGS=(-c release --arch arm64 --arch x86_64 -Xswiftc -file-prefix-map -Xswiftc "$PWD=.")
swift build "${FLAGS[@]}"
BIN="$(swift build "${FLAGS[@]}" --show-bin-path)/Afterimage"

APP=dist/Afterimage.app
rm -rf dist && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Afterimage"
strip -S -x "$APP/Contents/MacOS/Afterimage" # drop debug symbols, which also hold build paths
cp Resources/Info.plist "$APP/Contents/Info.plist"
cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp Resources/phone.html "$APP/Contents/Resources/phone.html"
cp CHANGELOG.md "$APP/Contents/Resources/CHANGELOG.md"
cp LICENSE "$APP/Contents/Resources/LICENSE"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"
codesign --force --sign "$IDENTITY" "$APP"
codesign --verify --deep --strict "$APP"

# Disk image: Afterimage.app next to an Applications shortcut
STAGE=dist/dmg
mkdir -p "$STAGE" && cp -R "$APP" "$STAGE/" && ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Afterimage" -srcfolder "$STAGE" -ov -format UDZO "dist/Afterimage-$VERSION-macOS.dmg" >/dev/null
rm -rf "$STAGE"
codesign --force --sign "$IDENTITY" "dist/Afterimage-$VERSION-macOS.dmg"

ls -1 dist/Afterimage-"$VERSION"-macOS.*
