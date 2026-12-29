"""Build the native DirectDesk Rust application and stage its pinned sidecars."""
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import tempfile
import sys

from prepare_backend import DESKTOP, ROOT
from stage_sidecar import stage


REQUIRED_LINUX_CODEC_SYMBOLS = frozenset(
    f"ff_{codec}_{backend}"
    for codec in ("h264", "hevc")
    for backend in ("nvenc_encoder", "nvdec_hwaccel", "amf_encoder", "vaapi_encoder", "vaapi_hwaccel")
)


def check_linux_codecs():
    # FFmpeg can finish successfully after silently skipping VA-API.
    archive = Path(os.environ["VCPKG_ROOT"]) / "installed/x64-linux/lib/libavcodec.a"
    output = subprocess.check_output(["nm", "-g", "--defined-only", archive], text=True)
    symbols = {line.split()[-1] for line in output.splitlines() if line.strip()}
    missing = REQUIRED_LINUX_CODEC_SYMBOLS.difference(symbols)
    if missing:
        raise RuntimeError("Incomplete FFmpeg hardware support: " + ", ".join(sorted(missing)))


def check_linux_dbus(binary):
    # GTK can load AT-SPI after startup when the file chooser opens.
    table = subprocess.check_output(["nm", "-D", "--defined-only", binary], text=True)
    if any(line.split()[-1].startswith(("dbus_", "_dbus_")) for line in table.splitlines() if line.strip()):
        raise RuntimeError("Private D-Bus symbols exported to system GTK modules")


FEATURES = "native,hwcodec"
BUNDLE = ROOT / "build/native"


def mac_bundle(release, bundle):
    contents = bundle / "DirectDesk.app/Contents"
    macos = contents / "MacOS"
    resources = contents / "Resources"
    for folder in (macos, resources):
        folder.mkdir(parents=True)
    shutil.copy2(release / "directdesk", macos / "DirectDesk")
    shutil.copy2(release / "service", macos / "service")
    shutil.copy2(DESKTOP / "flutter/macos/Runner/AppIcon.icns", resources)
    info = {
        "CFBundleName": "DirectDesk", "CFBundleExecutable": "DirectDesk",
        "CFBundleIdentifier": "io.github.john962-65.directdesk", "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "0.1.0", "CFBundleVersion": "1",
        "CFBundleIconFile": "AppIcon.icns", "NSHighResolutionCapable": True,
        "CFBundleURLTypes": [{"CFBundleURLSchemes": ["directdesk"]}],
        "NSMicrophoneUsageDescription": "DirectDesk uses the microphone for remote audio.",
        "NSCameraUsageDescription": "DirectDesk shares the camera with an authorized peer.",
        "NSLocalNetworkUsageDescription": "DirectDesk connects to devices on this LAN.",
    }
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    subprocess.run(["codesign", "--force", "--sign", "-", macos / "service"], check=True)
    return resources


def build_bundle():
    env = os.environ.copy()
    env["DIRECTDESK_REVISION"] = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], text=True, cwd=ROOT
    ).strip()
    env.setdefault("CARGO_TARGET_DIR", str(DESKTOP / "target"))
    release = Path(env["CARGO_TARGET_DIR"]).resolve() / "release"
    env["CARGO_TARGET_DIR"] = str(release.parent)
    if not env.get("DIRECTDESK_RELEASE_TAG"):
        env.pop("DIRECTDESK_RELEASE_TAG", None)

    def build(*options):
        # Cargo discovers the engine's .cargo/config.toml from its working
        # directory. Match the unit tests and the static MSVC codec runtime.
        subprocess.run(["cargo", "build", "--locked", "--release", *options],
                       cwd=DESKTOP, env=env, check=True)

    if sys.platform == "darwin":
        env.setdefault("MACOSX_DEPLOYMENT_TARGET", "11.0")
        build("-p", "rustdesk", "--bin", "service", "--features", FEATURES)
    if sys.platform == "win32":
        build("-p", "dylib_virtual_display")
    build("-p", "directdesk")
    with tempfile.TemporaryDirectory(dir=BUNDLE.parent) as tmp:
        work = Path(tmp)
        bundle = work / "bundle"
        bundle.mkdir()
        resources = bundle
        if sys.platform == "darwin":
            resources = mac_bundle(release, bundle)
        elif sys.platform == "win32":
            shutil.copy2(release / "directdesk.exe", bundle / "DirectDesk.exe")
            shutil.copy2(release / "dylib_virtual_display.dll", bundle)
            shutil.copy2(DESKTOP / "src/version.rs", BUNDLE.parent / "windows-version.rs")
        else:
            if sys.platform == "linux":
                check_linux_dbus(release / "directdesk")
            shutil.copy2(release / "directdesk", bundle)
        stage(resources / "sidecar", work_dir=work, cache_dir=BUNDLE.parent / "sidecar-cache")
        if sys.platform == "darwin":
            app = bundle / "DirectDesk.app"
            subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
            subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
        previous = work / "previous"
        if BUNDLE.exists():
            os.replace(BUNDLE, previous)
        try:
            os.replace(bundle, BUNDLE)
        except OSError:
            if previous.exists() and not BUNDLE.exists():
                os.replace(previous, BUNDLE)
            raise
    print("Built", BUNDLE)


def main():
    if sys.argv[1:] == ["--print-features"]:
        print(FEATURES)
        return
    if sys.platform == "linux" and platform.machine() == "x86_64":
        check_linux_codecs()
    build_bundle()


if __name__ == "__main__":
    main()
