"""Create an architecture-specific ad-hoc signed DMG and verify its mounted contents."""
import argparse
from pathlib import Path
import platform
import plistlib
import subprocess
import tempfile

from release_files import DESKTOP, DIST, check_payload, stage_licenses, version


def run(*args):
    subprocess.run(args, check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("tag")
    parser.add_argument("arch", choices=["arm64", "x64"])
    args = parser.parse_args()
    parts = version(args.tag)
    arch = {"arm64": "arm64", "x64": "x86_64"}[args.arch]
    if platform.machine() != arch:
        raise ValueError("DMG build host does not match requested architecture")
    DIST.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=DIST.parent) as tmp:
        tmp = Path(tmp)
        output = tmp / f"DirectDesk-{args.tag[1:]}-macos-{args.arch}.dmg"
        image = tmp / "image"
        image.mkdir()
        app = image / "DirectDesk.app"
        run("ditto", DESKTOP / "flutter/build/macos/Build/Products/Release/RustDesk.app", app)
        contents = app / "Contents"
        (contents / "MacOS/RustDesk").rename(contents / "MacOS/DirectDesk")
        info = contents / "Info.plist"
        plist = plistlib.loads(info.read_bytes())
        plist.update(CFBundleName="DirectDesk", CFBundleDisplayName="DirectDesk", CFBundleExecutable="DirectDesk",
                     CFBundleIdentifier="io.github.john962-65.directdesk", CFBundleShortVersionString=".".join(parts.groups()[:3]))
        plist["NSLocalNetworkUsageDescription"] = "DirectDesk discovers and connects computers on this LAN for mouse sharing."
        for item in plist.get("CFBundleURLTypes", []):
            item.update(CFBundleURLName=plist["CFBundleIdentifier"], CFBundleURLSchemes=["directdesk"])
        info.write_bytes(plistlib.dumps(plist))
        stage_licenses(contents / "Resources/licenses")
        run("codesign", "--force", "--sign", "-", "--preserve-metadata=entitlements", app)
        (image / "Applications").symlink_to("/Applications")
        run("hdiutil", "create", "-ov", "-format", "UDZO", "-volname", "DirectDesk", "-srcfolder", image, output)
        mount = tmp / "mounted"
        run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, output)
        try:
            installed = mount / app.name
            run("codesign", "--verify", "--strict", "--deep", installed)
            for binary in ["MacOS/DirectDesk", "MacOS/service", "Resources/sidecar/easytier-core", "Resources/sidecar/easytier-cli"]:
                run("lipo", installed / "Contents" / binary, "-verify_arch", arch)
            check_payload(installed / "Contents/Resources", f"darwin-{args.arch}")
        finally:
            run("hdiutil", "detach", mount)
        output.replace(DIST / output.name)


if __name__ == "__main__":
    main()
