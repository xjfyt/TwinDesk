"""Allocate a shared desktop version and publish only a complete set of packages."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tomllib
import zipfile


def list_items(resource):
    endpoint = f"repos/{os.environ['GITHUB_REPOSITORY']}/{resource}?per_page=100"
    pages = subprocess.check_output(["gh", "api", "--paginate", "--slurp", endpoint])
    return [item for page in json.loads(pages) for item in page]


def next_version(version, tags):
    base, first = re.fullmatch(r"(\d+\.\d+\.\d+)-beta\.([1-9]\d*)", version).groups()
    prefix = f"v{base}-beta."
    numbers = [int(tag[len(prefix):]) for tag in tags
               if tag.startswith(prefix) and tag[len(prefix):].isdigit()]
    number = max(int(first), max(numbers, default=0) + 1)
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


def verify_packages(version):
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
            for binary in ("TwinDesk", "helpers/macshare-helper"):
                with archive.open(f"TwinDesk.app/Contents/MacOS/{binary}") as stream:
                    if stream.read(8) != b"\xcf\xfa\xed\xfe" + cpu.to_bytes(4, "little"):
                        raise ValueError(f"Wrong architecture: {mac} / {binary}")
        linux = Path(f"TwinDesk-{version}-Linux-{arch}.tar.gz")
        verify_linux(linux, arch)
        packages.extend([win, mac, linux])
    manifest = Path("SHA256SUMS.txt")
    with manifest.open("w") as out:
        for package in packages:
            with package.open("rb") as stream:
                print(hashlib.file_digest(stream, "sha256").hexdigest(), package, sep="  ", file=out)
    return [*packages, manifest]


def main(command):
    repo = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}"
    run = f"{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    sha = os.environ["GITHUB_SHA"]
    releases = list_items("releases")
    # Use the exact URL in the notes, not a prefix that also matches longer IDs.
    previous = next((r for r in releases if f"]({run})" in (r["body"] or "")), None)
    published = previous is not None and not previous["draft"]
    if command == "version":
        workspace = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]
        channel = tomllib.loads(Path("rust-toolchain.toml").read_text())["toolchain"]["channel"]
        tags = {t["name"] for t in list_items("tags")}
        tags.update(r["tag_name"] for r in releases)
        version = previous["tag_name"][1:] if previous else next_version(workspace["version"], tags)
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"version={version}", file=out)
            print(f"published={str(published).lower()}", file=out)
            print(f"toolchain={channel}", file=out)
        return
    if command != "publish":
        raise ValueError(command)
    if published:
        print(f"Already published {previous['tag_name']} for {run}")
        return

    version = os.environ["VERSION"]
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
    notes = f"""**Windows**：按系统架构下载 x64 或 ARM64 安装包。ARM64 需要 Windows 11 和 .NET Framework 4.8.1。直接运行新安装包，在本机确认升级即可。正常的同目录交互升级会暂时停止并恢复原本运行的 TwinDesk 登录服务，保留原授权和配对。升级期间远程键鼠会短暂中断。若旧版应用内提示移除服务，请直接运行此页的新版安装包。建议两台电脑升级到同一版本。可在「影音」单独选择安装 MttVDD 虚拟显示驱动，安装后会持续保留设备。已有 VddSwitch 时检查其切换策略。
**macOS 13+**：Apple Silicon 选 arm64，Intel 选 x64。解压后将 TwinDesk.app 放入「应用程序」。若已有原版同名应用，请放入单独的子目录，避免覆盖。此包使用临时签名，未公证。
**Linux（实验性，Ubuntu 24.04）**：x86_64 选 x64，aarch64 选 arm64。解压 tar.gz 后以普通用户运行 `./TwinDesk/TwinDesk`，保留 helpers 目录。建议使用 X11，支持可选跨屏拖放，Wayland 剪贴板需兼容的数据控制协议或 XWayland 桥接。常驻需要桌面托盘支持。

Windows 和 macOS 新配置默认同步剪贴板中的文本、图片和文件。升级保留原有选择。要用系统复制粘贴文件，请在两端开启共享剪贴板和「文件共享 → 设置 → 同步系统剪贴板中的文件」，传输完成后再粘贴。

[移动端测试包]({repo}/releases?q=mobile-v)单独发布，Android 建议先用 standard，iOS 的 IPA 需要自行签名。使用手机时可在电脑「附近的设备」邀请手机回拨。手机占用主配对，已有电脑配对时请使用独立测试配置。

首次使用请在同一局域网内连接并核对配对码。双机、登录屏幕和 Touch ID 仍需实测。

[更新日志]({repo}/blob/{sha}/docs/08-progress/01-changelog.md) · [连接说明]({repo}/blob/{sha}/docs/02-getting-started/01-first-connection.md) · [构建记录]({run})
"""
    if not previous:
        subprocess.run(["gh", "release", "create", tag, "--target", sha, "--draft",
                        "--prerelease", "--title", f"TwinDesk {tag}", "--notes", notes], check=True)
    subprocess.run(["gh", "release", "upload", tag, *assets, "--clobber"], check=True)
    subprocess.run(["gh", "release", "edit", tag, "--draft=false", "--prerelease",
                    "--latest=false", "--target", sha], check=True)


if __name__ == "__main__":
    if sys.argv[1] == "verify-linux":
        verify_linux(sys.argv[2], sys.argv[3])
    else:
        main(sys.argv[1])
