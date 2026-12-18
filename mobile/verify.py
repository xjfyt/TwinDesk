"""Check the two native Android variants, unsigned iOS bundle and pinned sources."""
import hashlib
import os
from pathlib import Path
import plistlib
import tarfile
from zipfile import ZipFile


def require(ok, message):
    if not ok:
        raise ValueError(message)


def verify(root, version, number):
    base = f"TwinDesk-{version}"
    apks = [root / f"{base}-Android-{flavor}.apk" for flavor in ("standard", "full")]
    ios = root / f"{base}-iOS-unsigned.ipa"
    source = root / f"{base}-mobile-source.tar.gz"
    files = [*apks, ios, source]
    require(set(root.iterdir()) == set(files), "Missing or unexpected release assets")
    for path in [*apks, ios]:
        with ZipFile(path) as bundle:
            require(bundle.testzip() is None, f"Damaged zip: {path}")
            if path != ios:
                for item in ("AndroidManifest.xml", "classes.dex", "assets/web/viewer.html"):
                    require(bundle.getinfo(item).file_size > 0, item)
                continue
            app = "Payload/TwinDesk.app/"
            for item in ("web/viewer.html", "WebIOS/camera.html"):
                require(bundle.getinfo(app + item).file_size > 0, item)
            for name in ("TwinDesk", "Broadcast", "Share"):
                main = name == "TwinDesk"
                folder = app if main else app + f"PlugIns/{name}.appex/"
                info = plistlib.loads(bundle.read(folder + "Info.plist"))
                expected = "com.twindesk.ios" + ("" if main else "." + name.lower())
                require(info["CFBundleIdentifier"] == expected, f"Unexpected ID for {name}")
                require(info["CFBundleShortVersionString"] == version, "Wrong iOS version")
                require(info["CFBundleVersion"] == number, "Wrong iOS build")
                require(info["CFBundleExecutable"] == name, "Unexpected executable")
                require(bundle.getinfo(folder + name).file_size > 0, name)
    with tarfile.open(source, "r:gz") as archive:
        for item in ("LICENSE", "THIRD_PARTY_NOTICES", "android/app/build.gradle.kts",
                     "android/gradlew", "ios/project.yml", "ios/build.sh"):
            require(archive.getmember(f"{base}/{item}").isfile(), item)
    with (root / "SHA256SUMS.txt").open("w", encoding="ascii", newline="\n") as sums:
        for path in files:
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            print(digest, path.name, sep="  ", file=sums)


if __name__ == "__main__":
    verify(Path("packages"), os.environ["MOBILE_VERSION"], os.environ["BUILD_NUMBER"])
