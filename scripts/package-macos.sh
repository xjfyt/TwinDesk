#!/bin/sh
# Build an Apple Silicon development bundle, preserving executable modes.
set -eu
cd "$(dirname "$0")/.."
target=aarch64-apple-darwin
version=$(cargo metadata --locked --no-deps --format-version 1 |
    node -pe 'const pkg = JSON.parse(require("fs").readFileSync(0)).packages.find(p => p.name === "twindesk-desktop");
    const version = process.env.TWINDESK_BUILD_VERSION ?? pkg.version;
    if (!/^\d+\.\d+\.\d+(-beta\.[1-9]\d*)?$/.test(version)) throw Error("Invalid desktop version");
    version')
short=${version%%-*}
build=${version##*-beta.}
cargo build --release --locked --target "$target" --target-dir target -p twindesk-desktop
./scripts/build-helper.sh "$@" --arch arm64
work=$(mktemp -d target/mac-package.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/TwinDesk Rust.app"
bin="$app/Contents/MacOS"
mkdir -p "$bin/helpers" "$app/Contents/Resources" target/installer
cp LICENSE NOTICE target/helpers/TwinDesk.icns "$app/Contents/Resources/"
cp "target/$target/release/twindesk-desktop" "$bin/"
cp target/helpers/macshare-helper "$bin/helpers/"
cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>org.twindesk.rust</string>
  <key>CFBundleExecutable</key><string>twindesk-desktop</string>
  <key>CFBundleName</key><string>TwinDesk Rust</string>
  <key>CFBundleIconFile</key><string>TwinDesk.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$short</string>
  <key>CFBundleVersion</key><string>$build</string>
  <key>CFBundleGetInfoString</key><string>TwinDesk Rust $version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>发现并连接局域网中的已配对电脑，以共享键鼠和文件。</string>
  <key>NSAppleEventsUsageDescription</key><string>按下文件复制或粘贴快捷键时，读取 Finder 中选中的文件或当前文件夹。</string>
</dict></plist>
EOF
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$bin/helpers/macshare-helper"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "target/installer/TwinDesk-Rust-$version-macOS-arm64.zip"
