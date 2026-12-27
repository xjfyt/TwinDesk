#!/bin/sh
# TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.
# Adapted from TwinDesk 3.3.5 mac-helper/build.sh and linux-helper/build.sh.
set -eu

usage() {
    echo "Usage: $0 [--source-root PATH] [--arch arm64|x64]"
}

source_root=
arch=$(uname -m)
while [ "$#" -gt 0 ]; do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        --source-root|--arch)
            if [ -z "${2:-}" ]; then usage >&2; exit 2; fi
            case "$1" in
                --source-root) source_root=$2 ;;
                --arch) arch=$2 ;;
            esac
            shift 2 ;;
        *) usage >&2; exit 2 ;;
    esac
done

case "$arch" in
    x64|x86_64) arch=x86_64 ;;
    arm64|aarch64) arch=arm64 ;;
    *) usage >&2; exit 2 ;;
esac
case "$(uname -s)" in
    Darwin) xcrun --sdk macosx --find swiftc >/dev/null ;;
    Linux)
        case "$arch:$(uname -m)" in
            arm64:aarch64|x86_64:x86_64) ;;
            *) echo "Linux helper requires a native $arch host." >&2; exit 1 ;;
        esac ;;
    *) echo "Run this script on macOS or Linux." >&2; exit 1 ;;
esac

root=$(CDPATH= cd "$(dirname "$0")/.." && pwd -P)
out="$root/target/helpers"
mkdir -p "$out"
work=$(mktemp -d "$root/target/helper.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

if [ -z "$source_root" ]; then
    revision=3f1671592f6dd94fff7ad9b9904aca481a447766
    source_root="$work/src"
    git init -q "$source_root"
    git -C "$source_root" remote add origin https://github.com/InukaAsith/TwinDesk.git
    git -C "$source_root" fetch --depth=1 --no-tags --filter=blob:none origin "$revision"
    if [ "$(uname -s)" = Linux ]; then
        git -C "$source_root" sparse-checkout set --no-cone /LICENSE /linux-helper/src/ /linux-helper/pad/
    else
        git -C "$source_root" sparse-checkout set --no-cone \
            /LICENSE /mac-helper/Sources/macshare-helper/ /mac-helper/Sources/VirtualDisplayBridge/include/
    fi
    git -C "$source_root" checkout -q --detach "$revision"
fi

if [ "$(uname -s)" = Linux ]; then
    # Only the ordinary user-session helper. Rust handles the network lane.
    cp -R "$source_root/linux-helper/src" "$work/linux"
    python3 "$root/scripts/linux-xdnd.py" "$work/linux"
    "${CC:-cc}" -O2 -Wall -Wextra -std=gnu11 "$work"/linux/*.c \
        -o "$work/macshare-linuxhelper" -lX11 -lXi -lXtst -lXext -lXrandr -lXfixes -lm -pthread
    # Signal readiness after UI_DEV_CREATE succeeds. No device permissions change.
    sed '/^  uint8_t b\[12\];/i\  puts("ready"); fflush(stdout);' "$source_root/linux-helper/pad/pad.c" > "$work/pad.c"
    grep -q 'puts("ready")' "$work/pad.c"
    "${CC:-cc}" -O2 -Wall -Wextra -std=gnu11 "$work/pad.c" -o "$work/twindesk-pad"
    mv -f "$work/twindesk-pad" "$out/twindesk-pad"
    mv -f "$work/macshare-linuxhelper" "$out/macshare-linuxhelper"
    echo "Built $out/macshare-linuxhelper ($arch)"
    exit 0
fi

sources="$source_root/mac-helper/Sources"
helper="$sources/macshare-helper"
bridge="$sources/VirtualDisplayBridge/include"
for file in "$helper/main.swift" "$helper/Info.plist" "$bridge/module.modulemap" "$bridge/CGVirtualDisplayPrivate.h"; do
    if [ ! -f "$file" ]; then
        echo "Missing $file. Pass the TwinDesk 3.3.5 repository root to --source-root." >&2
        exit 1
    fi
done

cp "$helper/Info.plist" "$work/Info.plist"
mkdir "$work/swift"
cp "$helper"/*.swift "$work/swift/"
# Keep the upstream checkout untouched. Synchronize local/remote button-up
# with the file-promise session and hide its source panel before releasing.
git -C "$work/swift" apply --no-index "$root/scripts/mac-drag.patch"
# Backport InukaAsith/TwinDesk#574 (6d5505a1) without changing the helper ABI.
git -C "$work/swift" apply --no-index "$root/scripts/mac-keyboard.patch"
# Run on the build host even when the helper targets a different architecture.
xcrun --sdk macosx swiftc -swift-version 5 "$work/swift/SyntheticMods.swift" \
    "$root/scripts/MacKeyboardTests.swift" -o "$work/keyboard-tests"
"$work/keyboard-tests"
sed -i '' 's|"TwinDesk/unlock"|"TwinDesk-Rust/unlock"|' "$work/swift/Unlock.swift"
grep -q '"TwinDesk-Rust/unlock"' "$work/swift/Unlock.swift"
plutil -replace CFBundleIdentifier -string org.twindesk.rust.helper "$work/Info.plist"
plutil -replace CFBundleName -string "TwinDesk Helper" "$work/Info.plist"
xcrun --sdk macosx swiftc -O -swift-version 5 -target "$arch-apple-macos13.0" \
    -I "$bridge" \
    -framework CoreGraphics -framework AppKit -framework ApplicationServices \
    -framework IOKit -framework ScreenCaptureKit -framework CoreMedia -framework NetFS \
    -framework CoreBluetooth -framework CoreWLAN -framework CoreLocation \
    -framework LocalAuthentication -framework CryptoKit -lsqlite3 \
    -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __info_plist -Xlinker "$work/Info.plist" \
    "$work/swift"/*.swift -o "$work/macshare-helper"
mv -f "$work/macshare-helper" "$out/macshare-helper"
mkdir "$work/media"
cp "$root/scripts/Media.swift" "$work/media/main.swift"
cp "$helper/VirtualDisplay.swift" "$helper/Apps.swift" "$work/media/"
# The upstream helper writes float32 stereo to fd 3. Convert it locally to
# the same signed 16-bit PCM sent by the Windows helper, on stdout.
sed 's/Darwin.write(3, p + off, n - off)/writeSamples(p + off, n - off)/' \
    "$helper/Audio.swift" > "$work/media/Audio.swift"
grep -q 'writeSamples(p + off' "$work/media/Audio.swift"
plutil -replace CFBundleIdentifier -string org.twindesk.rust.media "$work/Info.plist"
plutil -replace CFBundleName -string "TwinDesk Media" "$work/Info.plist"
plutil -insert NSCameraUsageDescription -string "Share camera video with the paired computer after both users agree." "$work/Info.plist"
xcrun --sdk macosx swiftc -O -swift-version 5 -target "$arch-apple-macos13.0" \
    -I "$bridge" -framework CoreGraphics -framework AppKit -framework ScreenCaptureKit \
    -framework CoreMedia -framework AVFoundation -framework CoreImage -framework ApplicationServices \
    -framework AudioToolbox -framework CoreAudio \
    -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __info_plist -Xlinker "$work/Info.plist" \
    "$work/media"/*.swift -o "$work/TwinDesk-media"
mv -f "$work/TwinDesk-media" "$out/TwinDesk-media"
if [ ! -f "$root/crates/desktop/assets/TwinDesk.icns" ]; then
    echo "Missing $root/crates/desktop/assets/TwinDesk.icns." >&2
    exit 1
fi
cp "$root/crates/desktop/assets/TwinDesk.icns" "$out/TwinDesk.icns"
echo "Built $out/macshare-helper ($arch)"
