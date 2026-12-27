"""Prepare the disposable upstream checkout and corresponding source archive."""
import os
from pathlib import Path
import re
import subprocess
import tarfile
import time

from verify import require


def version_code(now):
    # Both calling workflows share the same time base. Keep room below Android's
    # 2,100,000,000 limit and reject out-of-order publication in check_release.py.
    code = int(now) - 1_735_689_600 + 1_000_000  # 2025-01-01 UTC
    require(30305 < code <= 2_100_000_000, "Android versionCode out of range")
    return code


def git(src, *args):
    return subprocess.check_output(["git", *args], cwd=src).decode().strip()


def apply_patches(src):
    patches = sorted(Path(__file__).resolve().with_name("patches").glob("*.patch"))
    require(patches, "Missing Android patches")
    for patch in patches:
        git(src, "apply", "--index", "--whitespace=error", str(patch))
    changed = git(src, "diff", "--cached", "--name-only", "--no-renames").splitlines()
    require(changed and all(name.startswith("android/app/src/") for name in changed),
            "Unexpected path in Android patch")
    main = Path(src) / "android/app/src/main"
    kotlin = main / "java/com/twindesk/android"
    for path, marker in (
        (kotlin / "Updates.kt", 'REPO = "xjfyt/TwinDesk"'),
        (kotlin / "Updates.kt", "withApproval(d, asked) { s.commit(back.intentSender) }"),
        (kotlin / "Input.kt", "tabletPolicy"),
        (kotlin / "Core.kt", "switchBusy()"),
        (kotlin / "Core.kt", "qr = nonce.isNotEmpty()"),
        (kotlin / "NowPlaying.kt", 'msg("phone.playback.state"'),
        (kotlin / "MediaPage.kt", "player.allow(request)"),
        (kotlin / "Preview.kt", "class TabletPreview"),
        (kotlin / "Preview.kt", "class PreviewService : Service()"),
        (kotlin / "MediaPage.kt", "PreviewPanel(core, name, v)"),
        (kotlin / "Core.kt", "preview.receive(t, m, route)"),
        (kotlin / "TabletChat.kt", "td.chat.hello"),
        (kotlin / "TabletChat.kt", "core.sync.tabletHost == route.id"),
        (kotlin / "TabletChat.kt", "td.chat.ack"),
        (kotlin / "Tiles.kt", "rowHeight * layout.rows"),
        (kotlin / "Link.kt", 'tabletSession = m.optInt("tdTablet") == 1'),
        (kotlin / "MainActivity.kt", "TabletSetup(core, host, v)"),
        (kotlin / "Setup.kt", '"tabletInput" -> core.input.openSettings()'),
        (kotlin / "PhysicalRemote.kt", "requestPointerCapture()"),
        (kotlin / "TabletEdge.kt", "TYPE_ACCESSIBILITY_OVERLAY"),
        (kotlin / "Remote.kt", "tabletEdge?.consume()"),
        (kotlin / "Remote.kt", "PhysicalRemote("),
        (main / "assets/web/remote.js", "physicalMouse"),
    ):
        require(marker in path.read_text(), f"Missing Android feature in {path}")
    return changed


def prepare(src, dist, version, revision, code):
    require(re.fullmatch(r"\d+\.\d+\.\d+", version), "Wrong mobile version")
    require(git(src, "rev-parse", "HEAD") == revision and not git(src, "status", "--porcelain"),
            "Expected a clean pinned upstream checkout")
    gradle = src / "android/app/build.gradle.kts"
    build = gradle.read_text()
    require(f'versionName = "{version}"' in build, "Wrong Android version")
    for old, new in (
        ("versionCode = 30305", f"versionCode = {code}"),
        ('signingConfig = signingConfigs.getByName("debug")', 'signingConfig = null'),
    ):
        require(build.count(old) == 1, f"Expected Gradle setting: {old}")
        build = build.replace(old, new)
    gradle.write_text(build.replace(
        "// Sideloaded from GitHub releases: signed with this machine's debug key until a release key exists.",
        "// xjfyt/TwinDesk signs the full APK separately on the release runner."))

    changed = apply_patches(src)
    # Include added files and actual Gradle settings, keeping the upstream
    # revision as the archive's base. Never walk local build or secret paths.
    base = f"TwinDesk-{version}"
    dist.mkdir(parents=True, exist_ok=True)
    source = dist / f"{base}-mobile-source.tar.gz"
    tracked = git(src, "ls-files", "-z", "--", "LICENSE", "THIRD_PARTY_NOTICES", "licenses",
                  "android", "ios").rstrip("\0").split("\0")
    with tarfile.open(source, "w:gz", pax_headers={"comment": revision}) as archive:
        for name in tracked:
            path = src / name
            require(path.is_file() and not path.is_symlink(), f"Unexpected source: {name}")
            archive.add(path, arcname=f"{base}/{name}", recursive=False)
    with tarfile.open(source, "r:gz") as archive:
        for name in [*changed, "android/app/build.gradle.kts"]:
            require(archive.extractfile(f"{base}/{name}").read() == (src / name).read_bytes(),
                    f"Android source mismatch: {name}")


if __name__ == "__main__":
    code = version_code(time.time())
    prepare(Path("upstream"), Path("dist"), os.environ["MOBILE_VERSION"],
            os.environ["UPSTREAM_SHA"], code)
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        print(f"android_code={code}", file=out)
