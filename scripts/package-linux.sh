#!/bin/sh
# Native GNU/Linux desktop and its unprivileged JSONL helper.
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
case "$(uname -s):$arch:$(uname -m)" in
    Linux:x64:x86_64|Linux:x86_64:x86_64) arch=x64; target=x86_64-unknown-linux-gnu ;;
    Linux:arm64:aarch64|Linux:aarch64:aarch64) arch=arm64; target=aarch64-unknown-linux-gnu ;;
    *) echo "Use a native x64 or ARM64 Linux host matching --arch." >&2; exit 1 ;;
esac
version=$(python3 - <<'PY'
import os, re, tomllib
with open("Cargo.toml", "rb") as f:
    version = os.environ.get("TWINDESK_BUILD_VERSION", tomllib.load(f)["workspace"]["package"]["version"])
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?", version):
    raise SystemExit("Invalid desktop version")
print(version)
PY
)
cargo build --locked --release --target "$target" --target-dir target -p twindesk-desktop
set -- --arch "$arch"
if [ -n "$source_root" ]; then set -- "$@" --source-root "$source_root"; fi
sh scripts/build-helper.sh "$@"

mkdir -p target/installer
work=$(mktemp -d target/linux-package.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
app="$work/TwinDesk"
install -d "$app/helpers"
install -m 755 "target/$target/release/twindesk-desktop" "$app/TwinDesk"
install -m 755 target/helpers/macshare-linuxhelper "$app/helpers/"
install -m 755 target/helpers/twindesk-pad "$app/helpers/"
install -m 644 LICENSE NOTICE "$app/"
archive="TwinDesk-$version-Linux-$arch.tar.gz"
tar -czf "$work/$archive" -C "$work" TwinDesk
python3 scripts/desktop-beta.py verify-linux "$work/$archive" "$arch"
mv -f "$work/$archive" "target/installer/$archive"
echo "Built target/installer/$archive"
