#!/bin/sh
# Builds target/swarmwatch.app (a menu bar app with no Dock icon) and a zip of it.
# SIGN_IDENTITY="Developer ID Application: …" signs it for distribution;
# without it the bundle is signed ad hoc, which runs on this Mac only.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(uname -m)
cargo build --release --locked

app=target/swarmwatch.app
mkdir -p "$app/Contents/MacOS"
cp target/release/swarmwatch "$app/Contents/MacOS/swarmwatch"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>swarmwatch</string>
  <key>CFBundleIdentifier</key><string>io.github.renkoya1.swarmwatch</string>
  <key>CFBundleExecutable</key><string>swarmwatch</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHumanReadableCopyright</key><string>MIT License</string>
</dict>
</plist>
PLIST

if [ -n "${SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$app"
else
  codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"

zip="target/swarmwatch-${version}-macos-${arch}.zip"
ditto -c -k --keepParent "$app" "$zip"
echo "$app"
echo "$zip"
shasum -a 256 "$zip"
