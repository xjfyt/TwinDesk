"""Publish all-platform betas or stage a complete stable draft for manual review."""

import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tarfile
import time
import tomllib
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from mobile.verify import checksums, verify as verify_mobile


def list_items(resource):
    endpoint = f"repos/{os.environ['GITHUB_REPOSITORY']}/{resource}?per_page=100"
    pages = subprocess.check_output(["gh", "api", "--paginate", "--slurp", endpoint])
    return [item for page in json.loads(pages) for item in page]


def next_version(version, tags, channel="beta"):
    match = re.fullmatch(r"([0-9]+\.[0-9]+\.[0-9]+)(?:-beta\.([1-9][0-9]*))?", version)
    if not match or channel not in ("beta", "stable"):
        raise ValueError(f"Invalid {channel} version: {version}")
    base, first = match.groups()
    if channel == "stable":
        if first or f"v{base}" in tags:
            raise ValueError(f"Expected an unused stable workspace version, got {version}")
        return base
    # After a stable tag, normal pushes start the next patch series.
    while f"v{base}" in tags:
        series, patch = base.rsplit(".", 1)
        base = f"{series}.{int(patch) + 1}"
        first = None
    prefix = f"v{base}-beta."
    numbers = [int(tag[len(prefix):]) for tag in tags
               if tag.startswith(prefix) and tag[len(prefix):].isdigit()]
    number = max(int(first or 1), max(numbers, default=0) + 1)
    if number >= 65535:
        raise ValueError("The Windows revision 65535 is reserved for the stable release")
    return f"{base}-beta.{number}"


def verify_linux(path, arch):
    machine = {"x64": 62, "arm64": 183}[arch]  # EM_X86_64, EM_AARCH64
    with tarfile.open(path, "r:gz") as archive:
        for binary in ("TwinDesk/TwinDesk", "TwinDesk/helpers/macshare-linuxhelper", "TwinDesk/helpers/twindesk-pad"):
            member = archive.getmember(binary)
            if not member.isfile() or member.mode != 0o755:
                raise ValueError(f"Invalid executable: {path} / {binary}")
            with archive.extractfile(member) as stream:
                header = stream.read(64)
                if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
                        or int.from_bytes(header[18:20], "little") != machine):
                    raise ValueError(f"Wrong architecture: {path} / {binary}")


def verify_desktop(version):
    packages = []
    for arch, cpu in (("x64", 0x01000007), ("arm64", 0x0100000C)):
        win = Path(f"TwinDesk-{version}-{arch}.exe")
        mac = Path(f"TwinDesk-{version}-macOS-{arch}.zip")
        # Inno's bootstrapper is x86. Native payload PE headers are checked before ISCC.
        with win.open("rb") as stream:
            if stream.read(2) != b"MZ":
                raise ValueError(f"Invalid installer: {win}")
        with zipfile.ZipFile(mac) as archive:
            if archive.testzip() is not None:
                raise ValueError(f"Corrupt archive: {mac}")
            info = plistlib.loads(archive.read("TwinDesk.app/Contents/Info.plist"))
            if info.get("CFBundleGetInfoString") != f"TwinDesk {version}":
                raise ValueError(f"Wrong bundle version: {mac}")
            for binary in ("TwinDesk", "helpers/macshare-helper", "helpers/TwinDesk-media"):
                with archive.open(f"TwinDesk.app/Contents/MacOS/{binary}") as stream:
                    if stream.read(8) != b"\xcf\xfa\xed\xfe" + cpu.to_bytes(4, "little"):
                        raise ValueError(f"Wrong architecture: {mac} / {binary}")
        linux = Path(f"TwinDesk-{version}-Linux-{arch}.tar.gz")
        verify_linux(linux, arch)
        packages.extend([win, mac, linux])
    return packages


def verify_packages(version):
    packages = verify_desktop(version)
    packages.extend(verify_mobile(Path("mobile"), os.environ["MOBILE_VERSION"],
                                  os.environ["BUILD_NUMBER"], os.environ["UPSTREAM_SHA"]))
    return [*packages, checksums(Path("."), packages)]


def verify_upload(tag, sha, assets, stable):
    # A retried upload replaces matching names but leaves any other files in
    # the draft. Compare the entire remote set, including the manifest itself.
    expected = {}
    for path in assets:
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        expected[path.name] = (path.stat().st_size, f"sha256:{digest}")
    for attempt in range(4):
        if attempt:
            time.sleep(2 ** attempt)
        drafts = [r for r in list_items("releases") if r["tag_name"] == tag]
        if not drafts:
            continue
        draft = drafts[0]
        if (len(drafts) != 1 or not draft["draft"] or draft["target_commitish"] != sha
                or draft["prerelease"] == stable):
            raise ValueError(f"Unexpected release target or channel for {tag}")
        remote = draft["assets"]
        uploaded = {a["name"]: (a["size"], a.get("digest"))
                    for a in remote if a["state"] == "uploaded"}
        if len(remote) == len(expected) == len(assets) and uploaded == expected:
            return
    raise ValueError(f"Check the uploaded names, sizes and SHA-256 digests in the {tag} draft")


def stage(tag, sha, notes, assets, previous, stable):
    if not previous:
        flags = [] if stable else ["--prerelease"]
        subprocess.run(["gh", "release", "create", tag, "--target", sha, "--draft",
                        *flags, "--title", f"TwinDesk {tag}", "--notes", notes], check=True)
    # Only retries of this run can replace files in its own unpublished draft.
    flags = ["--clobber"] if previous else []
    subprocess.run(["gh", "release", "upload", tag, *assets, *flags], check=True)
    verify_upload(tag, sha, assets, stable)
    if stable:
        print(f"{tag} staged for review at {sha}. Verify the checksums before publishing.")
        return
    subprocess.run(["gh", "release", "edit", tag, "--draft=false", "--prerelease",
                    "--latest=false", "--target", sha], check=True)


def main(command):
    channel = os.environ.get("TWINDESK_CHANNEL", "beta")
    stable = channel == "stable"
    if stable and (os.environ.get("GITHUB_EVENT_NAME") != "workflow_dispatch"
                   or os.environ.get("GITHUB_REF") != "refs/heads/rust"):
        raise ValueError("Stable builds require a manual dispatch on rust")
    repo = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}"
    run = f"{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    sha = os.environ["GITHUB_SHA"]
    releases = list_items("releases")
    # Use the exact URL in the notes, not a prefix that also matches longer IDs.
    previous = next((r for r in releases if f"]({run})" in (r["body"] or "")), None)
    workspace = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]
    if previous:
        expected = (f"v{workspace['version']}" if stable else None)
        if (previous["target_commitish"] != sha or previous["prerelease"] == stable
                or (stable and previous["tag_name"] != expected)
                or (not stable and not re.fullmatch(r"v\d+\.\d+\.\d+-beta\.[1-9]\d*", previous["tag_name"]))):
            raise ValueError(f"Unexpected release linked to {run}")
    published = previous is not None and not previous["draft"]
    if command == "version":
        toolchain = tomllib.loads(Path("rust-toolchain.toml").read_text())["toolchain"]["channel"]
        tags = {t["name"] for t in list_items("tags")}
        tags.update(r["tag_name"] for r in releases)
        version = previous["tag_name"][1:] if previous else next_version(workspace["version"], tags, channel)
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"version={version}", file=out)
            print(f"published={str(published).lower()}", file=out)
            print(f"toolchain={toolchain}", file=out)
        return
    if command != "publish":
        raise ValueError(command)
    if published:
        print(f"Already published {previous['tag_name']} for {run}")
        return

    version = os.environ["VERSION"]
    if stable and version != next_version(workspace["version"], set(), "stable"):
        raise ValueError("Stable version mismatch")
    if not stable and not re.fullmatch(r"\d+\.\d+\.\d+-beta\.[1-9]\d*", version):
        raise ValueError("Unexpected beta version")
    tag = f"v{version}"
    if previous and (previous["tag_name"] != tag or previous["target_commitish"] != sha):
        raise ValueError(f"Check the existing draft for {run}")
    # Re-running only failed jobs may reuse an old version after another build succeeded.
    if any(t["name"] == tag for t in list_items("tags")) or any(
        r["tag_name"] == tag and r != previous for r in releases
    ):
        raise ValueError(f"{tag} is already taken. Check for drafts and re-run all jobs.")
    os.chdir("packages")
    assets = verify_packages(version)
    notes = f"""## 本版变化

- **跨屏键鼠**　修复 Windows 和 Mac 切屏后部分按键无法正常松开的问题。Windows 支持左右修饰键交错使用和 Ctrl 加滚轮缩放。鼠标松开失败时会重试，切回本机后可在「诊断」检查按键状态。
- **共享文件夹**　同步完成后立即暂停也会保存比对结果。索引保存失败时，独立的只读共享仍可上传。增量传输出错后，下一轮比对可重新复用文件块。
- **连接诊断**　在「多设备 → 共享方向」按设备查看心跳延迟、收发速度和文件权限。主连接诊断区分本机键鼠排队与心跳延迟，标出超过 5 秒未更新的读数。
- **设置搜索**　输入 `#` 只查设置，输入 `/` 只查页面。两种前缀都能搭配关键词使用。
- **Android**　快捷方式会随字体大小调整行高。自动安装更新会在下载后和提交前重新检查开关与版本，连接或配对期间延后安装。

## 下载和升级

建议所有设备一起升级。请核对同一条发布中 `SHA256SUMS.txt` 的文件摘要。桌面包按版本和架构命名，移动包沿用原生客户端版本 {os.environ['MOBILE_VERSION']}，附[上游基线](https://github.com/InukaAsith/TwinDesk/tree/{os.environ['UPSTREAM_SHA']})对应的修订源码及许可。

- **Windows**　选择 x64 或 ARM64 的 EXE。ARM64 需要 Windows 11 和 .NET Framework 4.8.1。安装包未做发行签名。同目录交互升级会暂时中断键鼠共享，保留授权和配对。
- **macOS 13+**　Apple Silicon 选 arm64，Intel 选 x64。解压后将 TwinDesk.app 放入「应用程序」。使用临时签名，未公证。如果升级后无法穿屏，请在系统设置中复核「辅助功能」与「输入监控」，然后重启 TwinDesk。
- **Linux**　Ubuntu 24.04 实验性支持。解压对应的 tar.gz，保留 helpers 目录，以普通用户运行 `./TwinDesk/TwinDesk`。建议使用 X11。
- **Android 10+**　仅提供一个 Android-full.apk 完整包。自 0.1.3 起使用固定发行证书，已安装同一证书版本的设备可尝试覆盖升级。0.1.2 和更早版本使用临时证书，首次迁移可能需要备份后卸载旧版，这会清除本地数据，需要重新配对和授权。
- **iPhone 和 iPad**　需要 iOS/iPadOS 16+。IPA 未签名，需要自行签名安装。请从本仓库的发布页获取更新，iOS 内置链接仍指向上游。

## 首次连接

电脑互连后，选择「多设备 → 手机与平板 → 平板协作」，核对「· Tablet」邀请和配对码。Android 平板需要手动启用无障碍服务和光标共享。配对后可用普通 USB 数据线重连，电脑需要 adb，平板需要授权 USB 调试。还可单独邀请另一台手机「仅传文件」。

两台电脑有线连接可选 USB4 网络、以太网或支持双端串口的桥接线。普通双头 Type-C 数据线无法直接连接两台 USB 主机。[连接与限制]({repo}/blob/{sha}/docs/04-modules/02-link.md) · [多设备使用指南]({repo}/blob/{sha}/docs/11-hosts/01-desktop/01-overview.md)

Android versionCode: {os.environ.get("ANDROID_VERSION_CODE", "")}
Android certificate SHA-256: {os.environ.get("ANDROID_CERT_SHA256", "")}

首次使用请在同一局域网内连接并核对配对码。双机、Android 平板协作、登录屏幕和 Touch ID 仍需实测。

[更新日志]({repo}/blob/{sha}/docs/08-progress/01-changelog.md) · [连接说明]({repo}/blob/{sha}/docs/02-getting-started/01-first-connection.md) · [构建记录]({run})
"""
    stage(tag, sha, notes, assets, previous, stable)


if __name__ == "__main__":
    if sys.argv[1] == "verify-linux":
        verify_linux(sys.argv[2], sys.argv[3])
    else:
        main(sys.argv[1])
