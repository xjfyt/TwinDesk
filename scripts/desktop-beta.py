"""Publish all-platform betas or stage a complete stable draft for manual review."""

import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tarfile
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


def stage(tag, sha, notes, assets, previous, stable):
    if not previous:
        flags = [] if stable else ["--prerelease"]
        subprocess.run(["gh", "release", "create", tag, "--target", sha, "--draft",
                        *flags, "--title", f"TwinDesk {tag}", "--notes", notes], check=True)
    # Only retries of this run can replace files in its own unpublished draft.
    flags = ["--clobber"] if previous else []
    subprocess.run(["gh", "release", "upload", tag, *assets, *flags], check=True)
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
    notes = f"""请先核对下载包与本页 SHA256SUMS.txt 的 SHA-256 摘要。仓库已更名为 xjfyt/TwinDesk。Beta.7 及更早版本请从这里手动下载安装一次，后续可在「通用 → 软件更新」检查。

本版改进 Windows 与 macOS 的有线直连发现。本页同时提供六个桌面安装包和移动端测试包。请在两台电脑上同时升级，使用配套的程序与助手。

「连接」页支持链路本地网络直连和实验性 USB 串口直连。后者支持提供双端串口的 USB 2.0 桥接线或已配置的 USB CDC 设备模式，普通双头 Type-C 数据线无法直接连接两台 USB 主机。实体线缆兼容性和跨系统拖放仍待双机验证。详见[直连说明]({repo}/blob/{sha}/docs/04-modules/02-link.md)。

**Windows**：按系统架构下载 x64 或 ARM64 安装包。安装包未做发行签名。ARM64 需要 Windows 11 和 .NET Framework 4.8.1。直接运行新安装包，在本机确认升级即可。正常的同目录交互升级会暂时停止并恢复原本运行的 TwinDesk 登录服务，保留原授权和配对。升级期间远程键鼠会短暂中断。若旧版应用内提示移除服务，请直接运行此页的新版安装包。建议两台电脑升级到同一版本。可在「影音」单独选择安装 MttVDD 虚拟显示驱动，安装后会持续保留设备。已有 VddSwitch 时检查其切换策略。
**macOS 13+**：Apple Silicon 选 arm64，Intel 选 x64。解压后将 TwinDesk.app 放入「应用程序」。若已有原版同名应用，请放入单独的子目录，避免覆盖。此包使用临时签名，未公证。
**Linux（实验性，Ubuntu 24.04）**：x86_64 选 x64，aarch64 选 arm64。解压 tar.gz 后以普通用户运行 `./TwinDesk/TwinDesk`，保留 helpers 目录。建议使用 X11，支持可选跨屏拖放，Wayland 剪贴板需兼容的数据控制协议或 XWayland 桥接。常驻需要桌面托盘支持。

Windows 和 macOS 新配置默认同步剪贴板中的文本、图片和文件。升级保留原有选择。要用系统复制粘贴文件，请在两端开启共享剪贴板和「剪贴板 → 选项 → 同步系统剪贴板中的文件」，按提示核对收发权限，重新复制并等传输完成后再粘贴。

**手机和平板测试包**（[原生客户端 {os.environ['MOBILE_VERSION']}](https://github.com/InukaAsith/TwinDesk/tree/{os.environ['UPSTREAM_SHA']})，附对应源码及许可）

- Android 10+ 只提供 **Android-full.apk** 完整包。平板键鼠需手动启用 TwinDesk 无障碍服务，无需开启通知读取或短信权限。从本仓库首个固定签名版本起，较新构建可覆盖同签名安装。旧临时签名版本可能需要先备份再重装一次，卸载会清除本地数据。
- iPhone 和 iPad 需要 iOS/iPadOS 16+。IPA 未签名，需要自行签名后安装。
- Android 应用内检查本仓库正式版。预发布包请从本页手动下载。
- 保留电脑主连接，在「连接 → 手机与平板」选择「平板协作」，核对「· Tablet」邀请与配对码。剪贴板和文件遵循共享设置，切换键鼠目标后可控制 Android。若只需文件，选「仅传文件」。
- Android 平板首次通过局域网完成「平板协作」配对后，也可通过普通 USB 数据线重连。电脑需安装 adb，平板需手动授权 USB 调试。[跨端使用说明]({repo}/blob/{sha}/docs/04-modules/02-link.md)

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
