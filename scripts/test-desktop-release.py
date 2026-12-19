"""Offline checks for the desktop release workflow (Python 3.11+)."""

from contextlib import chdir
import importlib.util
import os
from pathlib import Path
import plistlib
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile


spec = importlib.util.spec_from_file_location("desktop", Path(__file__).with_name("desktop-beta.py"))
desktop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(desktop)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        root = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(chdir(root))
        self.enterContext(patch.dict(os.environ, {
            "TWINDESK_CHANNEL": "stable", "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REF": "refs/heads/rust", "GITHUB_SERVER_URL": "https://github.com",
            "GITHUB_REPOSITORY": "xjfyt/TwinDesk", "GITHUB_RUN_ID": "23",
            "GITHUB_SHA": "a" * 40, "GITHUB_OUTPUT": str(Path(root) / "outputs"),
            "VERSION": "0.1.0",
            "MOBILE_VERSION": "3.3.5", "BUILD_NUMBER": "11", "UPSTREAM_SHA": "b" * 40,
        }))
        Path("Cargo.toml").write_text('[workspace.package]\nversion = "0.1.0"')
        Path("rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.1"')
        Path("packages").mkdir()
        self.items = {"tags": [{"name": "v0.1.0-beta.7"}], "releases": []}
        self.enterContext(patch.object(desktop, "list_items", self.items.__getitem__))
        self.cli = self.enterContext(patch.object(desktop.subprocess, "run"))

    @patch.object(desktop, "verify_packages", return_value=["example.exe"])
    def test_default_beta_and_next_patch(self, verify):
        del os.environ["TWINDESK_CHANNEL"]
        desktop.main("version")
        self.assertIn("version=0.1.0-beta.8\n", Path("outputs").read_text())
        self.assertEqual(desktop.next_version("0.1.0", {"v0.1.0"}), "0.1.1-beta.1")
        os.environ["VERSION"] = "0.1.0-beta.8"
        desktop.main("publish")
        verify.assert_called_once_with("0.1.0-beta.8")
        self.assertIn("--prerelease", self.cli.call_args.args[0])
        self.assertIn("--draft=false", self.cli.call_args.args[0])
        self.assertIn("--latest=false", self.cli.call_args.args[0])

    @patch.object(desktop, "verify_packages", return_value=["example.exe"])
    def test_stable_only_stages_a_draft(self, verify):
        desktop.main("version")
        self.assertEqual(Path("outputs").read_text().splitlines(),
                         ["version=0.1.0", "published=false", "toolchain=1.100.1"])
        desktop.main("publish")
        verify.assert_called_once_with("0.1.0")
        create, upload = [call.args[0] for call in self.cli.call_args_list]
        self.assertIn("--draft", create)
        self.assertNotIn("--prerelease", create)
        self.assertEqual(upload, ["gh", "release", "upload", "v0.1.0", "example.exe"])

    def test_mobile_assets_and_desktop_share_a_single_flat_manifest(self):
        os.chdir("packages")
        packages = [Path(f"desktop-{i}") for i in range(6)]
        for path in packages:
            path.write_bytes(b"desktop")
        self.enterContext(patch.object(desktop, "verify_desktop", side_effect=lambda v: packages.copy()))
        Path("mobile").mkdir()
        base = "TwinDesk-3.3.5"
        with ZipFile(f"mobile/{base}-Android-full.apk", "w") as apk:
            for name in ("AndroidManifest.xml", "classes.dex", "assets/web/viewer.html"):
                apk.writestr(name, b"test")
        with ZipFile(f"mobile/{base}-iOS-unsigned.ipa", "w") as ipa:
            root = "Payload/TwinDesk.app/"
            for name in ("web/viewer.html", "WebIOS/camera.html"):
                ipa.writestr(root + name, b"test")
            for name, suffix in (("TwinDesk", ""), ("Share", ".share"), ("Broadcast", ".broadcast")):
                folder = root + (f"PlugIns/{name}.appex/" if suffix else "")
                ipa.writestr(folder + name, b"test")
                ipa.writestr(folder + "Info.plist", plistlib.dumps({
                    "CFBundleIdentifier": "com.twindesk.ios" + suffix,
                    "CFBundleShortVersionString": "3.3.5", "CFBundleVersion": "11",
                    "CFBundleExecutable": name,
                }))
        with tarfile.open(f"mobile/{base}-mobile-source.tar.gz", "w:gz",
                          pax_headers={"comment": "b" * 40}) as archive:
            for name in ("LICENSE", "THIRD_PARTY_NOTICES", "android/app/build.gradle.kts",
                         "android/app/src/full/AndroidManifest.xml", "android/gradlew", "ios/project.yml", "ios/build.sh"):
                archive.addfile(tarfile.TarInfo(f"{base}/{name}"))
        assets = desktop.verify_packages("0.1.0")
        self.assertEqual(len(assets), 10)
        self.assertEqual([p.name for p in assets if p.suffix == ".apk"], [f"{base}-Android-full.apk"])
        self.assertEqual(assets[-1], Path("SHA256SUMS.txt"))
        self.assertEqual([line.split("  ")[1] for line in assets[-1].read_text().splitlines()],
                         [path.name for path in assets[:-1]])
        with patch.dict(os.environ, {"UPSTREAM_SHA": "c" * 40}), self.assertRaises(ValueError):
            desktop.verify_packages("0.1.0")
        extra = Path("mobile/extra.apk")
        extra.touch()
        with self.assertRaises(ValueError):
            desktop.verify_packages("0.1.0")
        extra.unlink()
        assets[-2].unlink()
        with self.assertRaises(ValueError):
            desktop.verify_packages("0.1.0")

    def test_published_and_unrelated_tags_cannot_be_replaced(self):
        self.items["releases"].append({
            "tag_name": "v0.1.0", "target_commitish": "a" * 40, "prerelease": False,
            "draft": False, "body": "[run](https://github.com/xjfyt/TwinDesk/actions/runs/23)",
        })
        desktop.main("publish")
        os.environ["GITHUB_RUN_ID"] = "2"
        for action in ("version", "publish"):
            with self.assertRaises(ValueError):
                desktop.main(action)
        self.cli.assert_not_called()

    def test_stable_cannot_be_triggered_on_push(self):
        os.environ["GITHUB_EVENT_NAME"] = "push"
        with self.assertRaises(ValueError):
            desktop.main("publish")
        self.cli.assert_not_called()


if __name__ == "__main__":
    unittest.main()
