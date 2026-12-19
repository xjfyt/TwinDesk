#!/bin/sh
# Build a single-architecture bundle, preserving executable modes.
set -eu
cd "$(dirname "$0")/.."
arch=$(uname -m)
source_root=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?missing architecture} ;;
        --source-root) source_root=${2:?missing source root} ;;
        *) echo "Usage: $0 [--arch arm64|x64] [--source-root PATH]" >&2; exit 2 ;;
    esac
    shift 2
done
case "$arch" in
    arm64|aarch64) arch=arm64; cpu=arm64; target=aarch64-apple-darwin ;;
    x64|x86_64) arch=x64; cpu=x86_64; target=x86_64-apple-darwin ;;
    *) echo "Unsupported macOS architecture: $arch" >&2; exit 2 ;;
esac
export MACOSX_DEPLOYMENT_TARGET=13.0
version=$(cargo metadata --locked --no-deps --format-version 1 |
    node -pe 'const pkg = JSON.parse(require("fs").readFileSync(0)).packages.find(p => p.name === "twindesk-desktop");
    const version = process.env.TWINDESK_BUILD_VERSION ?? pkg.version;
    if (!/^\d+\.\d+\.\d+(-beta\.[1-9]\d*)?$/.test(version)) throw Error("Invalid desktop version");
    version')
short=${version%%-*}
# Keep CFBundleVersion increasing across beta and stable channels on CI.
build=${GITHUB_RUN_NUMBER:-${version##*-beta.}}
cargo build --release --locked --target "$target" --target-dir target -p twindesk-desktop
set -- --arch "$arch"
if [ -n "$source_root" ]; then set -- "$@" --source-root "$source_root"; fi
./scripts/build-helper.sh "$@"
work=$(mktemp -d target/mac-package.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/TwinDesk.app"
bin="$app/Contents/MacOS"
mkdir -p "$bin/helpers" "$app/Contents/Resources" target/installer
cp LICENSE NOTICE "$app/Contents/Resources/"
cp crates/desktop/assets/TwinDesk.icns "$app/Contents/Resources/TwinDeskLight.icns"
cp "target/$target/release/twindesk-desktop" "$bin/TwinDesk"
cp target/helpers/macshare-helper target/helpers/TwinDesk-media "$bin/helpers/"
for file in "$bin/TwinDesk" "$bin/helpers/macshare-helper" "$bin/helpers/TwinDesk-media"; do
    if [ "$(lipo -archs "$file")" != "$cpu" ]; then
        echo "Expected $cpu in $file" >&2
        exit 1
    fi
done
cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>org.twindesk.rust</string>
  <key>CFBundleExecutable</key><string>TwinDesk</string>
  <key>CFBundleName</key><string>TwinDesk</string>
  <key>CFBundleIconFile</key><string>TwinDeskLight.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$short</string>
  <key>CFBundleVersion</key><string>$build</string>
  <key>CFBundleGetInfoString</key><string>TwinDesk $version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSCameraUsageDescription</key><string>双方同意后向配对电脑分享摄像头画面。</string>
  <key>NSMicrophoneUsageDescription</key><string>双方同意后向配对电脑分享麦克风声音。</string>
  <key>NSAudioCaptureUsageDescription</key><string>双方同意后向配对电脑分享系统声音。</string>
  <key>NSLocalNetworkUsageDescription</key><string>发现并连接局域网中的已配对电脑，以共享键鼠和文件。</string>
  <key>NSBluetoothAlwaysUsageDescription</key><string>双方选择蓝牙键鼠时，为已配对电脑建立加密的辅助输入通道。</string>
  <key>NSAppleEventsUsageDescription</key><string>按下文件复制或粘贴快捷键时，读取 Finder 中选中的文件或当前文件夹。在任务接续中按你的选择读取浏览器当前标签的网页地址。</string>
</dict></plist>
EOF
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$bin/helpers/macshare-helper"
codesign --force --sign - "$bin/helpers/TwinDesk-media"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "$work/package.zip"
mv -f "$work/package.zip" "target/installer/TwinDesk-$version-macOS-$arch.zip"
