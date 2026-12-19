"""Exercise update gates without creating, reading or signing with any private key."""
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch
import io

from check_release import check_apk, check_history
from prepare_android import version_code


class ReleaseTests(TestCase):
    def test_code_is_shared_across_callers_and_bounded(self):
        now = 1_800_000_000
        self.assertGreater(version_code(now), 30305)
        self.assertEqual(version_code(now + 1), version_code(now) + 1)
        for bad in (0, 4_000_000_000):
            with self.assertRaises(ValueError):
                version_code(bad)

    def test_order_across_standalone_beta_stable_and_retries(self):
        cert = "c" * 64
        body = f"[build](run12)\nAndroid versionCode: 53001\nAndroid certificate SHA-256: {cert}"
        check_history(53002, ["legacy", body], "run2", cert)
        check_history(53001, [body], "run12", cert)
        for code, run, fingerprint in ((53000, "run2", cert), (53001, "run1", cert),
                                       (53002, "run12", cert), (53002, "run2", "d" * 64)):
            with self.assertRaises(ValueError):
                check_history(code, [body], run, fingerprint)

    def test_apk_must_have_one_pinned_certificate_and_matching_version(self):
        cert = "c" * 64
        signature = f"Signer #1 certificate SHA-256 digest: {cert}\n"
        info = "package: name='com.twindesk.android' versionCode='43001' versionName='3.3.5'\n"
        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = b"versionCode = 43001\nsigningConfig = null\n"
            with tarfile.open(root / "TwinDesk-3.3.5-mobile-source.tar.gz", "w:gz") as archive:
                entry = tarfile.TarInfo("TwinDesk-3.3.5/android/app/build.gradle.kts")
                entry.size = len(source)
                archive.addfile(entry, io.BytesIO(source))
            with patch("subprocess.check_output", side_effect=[signature, info]):
                check_apk(root, root, "3.3.5", 43001, cert)
            modern = signature.replace("Signer #1", "V3.0 Signer:")
            with patch("subprocess.check_output", side_effect=[modern, info]):
                check_apk(root, root, "3.3.5", 43001, cert)
            for report, badging in ((modern + signature, info), (modern.replace(cert, "d" * 64), info),
                                    (signature.replace(cert, "d" * 64), info),
                                    (signature + signature, info),
                                    (signature, info.replace("43001", "30305")),
                                    (signature, info.replace(".android", ".other"))):
                with patch("subprocess.check_output", side_effect=[report, badging]), self.assertRaises(ValueError):
                    check_apk(root, root, "3.3.5", 43001, cert)


if __name__ == "__main__":
    main()
