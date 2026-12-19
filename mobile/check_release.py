"""Check signed APK identity and release order in either serialized publisher."""
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile

from verify import require


def check_history(code, releases, run, cert):
    for body in releases:
        match = re.search(r"^Android versionCode: ([1-9][0-9]*)\s*$", body, re.M)
        if not match:
            continue  # releases before TD-128
        require(f"Android certificate SHA-256: {cert}" in body, "Android signing certificate changed")
        old = int(match[1])
        if f"]({run})" in body:
            require(code == old, "Draft belongs to another APK; retry only failed jobs")
        else:
            require(code > old, f"Android build {code} superseded by {old}; build again")


def check_apk(root, tools, version, code, cert):
    require(re.fullmatch("[0-9a-f]{64}", cert), "Set ANDROID_CERT_SHA256 to 64 lowercase hex digits")
    require(30305 < code <= 2_100_000_000, "Invalid Android versionCode")
    apk = root / f"TwinDesk-{version}-Android-full.apk"

    def run(*args):
        return subprocess.check_output(args, text=True)

    report = run(tools / "apksigner", "verify", "--print-certs", apk)
    # Build Tools 37 reports "V3.0 Signer:" instead of "Signer #1".
    signers = re.findall(
        r"^(?:Signer #\d+|V\d+(?:\.\d+)? Signer:) certificate SHA-256 digest: ([a-fA-F0-9]{64})$",
        report, re.M)
    require(signers == [cert], "Unexpected Android APK signing identity")
    metadata = run(tools / "aapt", "dump", "badging", apk).splitlines()[0]
    require(metadata.startswith(f"package: name='com.twindesk.android' versionCode='{code}' versionName='{version}'"),
            "Wrong signed APK package or version")
    base = f"TwinDesk-{version}"
    with tarfile.open(root / f"{base}-mobile-source.tar.gz", "r:gz") as archive:
        gradle = archive.extractfile(f"{base}/android/app/build.gradle.kts").read().decode()
        require(f"versionCode = {code}\n" in gradle and "signingConfig = null" in gradle,
                "Android source archive does not match build")


if __name__ == "__main__":
    code = int(os.environ["ANDROID_VERSION_CODE"])
    cert = os.environ["ANDROID_CERT_SHA256"]
    check_apk(Path(sys.argv[1]), Path(sys.argv[2]), os.environ["MOBILE_VERSION"], code, cert)
    if len(sys.argv) > 3 and sys.argv[3] == "--publish":
        import json
        repo = os.environ["GITHUB_REPOSITORY"]
        run = f"https://github.com/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
        data = subprocess.check_output(["gh", "api", "--paginate", "--slurp",
                                        f"repos/{repo}/releases?per_page=100"])
        check_history(code, (r.get("body") or "" for page in json.loads(data) for r in page), run, cert)
