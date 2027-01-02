"""Shared release naming, license inputs and checks on extracted packages."""
import hashlib
import json
import re
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "build/rustdesk"
PACKAGING = ROOT / "packaging"
DIST = ROOT / "build/dist"
PINS = json.loads((ROOT / "vendor/easytier/pins.json").read_text())
TAG = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta|rc)(?:\.?(0|[1-9]\d*))?)?", re.ASCII)


def version(tag):
    match = TAG.fullmatch(tag)
    if not match:
        raise ValueError("Expected vMAJOR.MINOR.PATCH with optional -alpha, -beta or -rc revision")
    return match


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def licenses():
    sources = {
        "AGPL-3.0.txt": ROOT / "LICENSE",
        "Apache-2.0.txt": ROOT / "upstream/directlink/LICENSE",
        "LGPL-3.0.txt": ROOT / "vendor/easytier/LICENSE",
        "GPL-3.0.txt": ROOT / "vendor/easytier/COPYING",
        "THIRD_PARTY_NOTICES.md": ROOT / "THIRD_PARTY_NOTICES.md",
        "easytier-2.6.4-zero-npcap.patch": ROOT / "patches/easytier-2.6.4-zero-npcap.patch",
        "easytier-2.6.4-linux-udp.patch": ROOT / "patches/easytier-2.6.4-linux-udp.patch",
        "sidecar-pins.json": ROOT / "vendor/easytier/pins.json",
        "rustdesk-1.5.4-native.patch": ROOT / "patches/rustdesk-1.5.4-native.patch",
        "rustdesk-1.5.4-latency.patch": ROOT / "patches/rustdesk-1.5.4-latency.patch",
        "hbb-common-desktop.patch": ROOT / "patches/hbb-common-desktop.patch",
        "rustdesk-1.5.4-motion.patch": ROOT / "patches/rustdesk-1.5.4-motion.patch",
        "rustdesk-1.5.4-workspace.patch": ROOT / "patches/rustdesk-1.5.4-workspace.patch",
        "hwcodec-0.8.0-low-latency.patch": ROOT / "patches/hwcodec-0.8.0-low-latency.patch",
        "vaapi_desktop.h": ROOT / "src/vaapi_desktop.h",
        "cuda_readback.h": ROOT / "src/cuda_readback.h",
        "cuda_capture.h": ROOT / "src/cuda_capture.h",
        "hwcodec-0.8.0-surfaces.patch": ROOT / "patches/hwcodec-0.8.0-surfaces.patch",
        "desktop_surface.h": ROOT / "src/desktop_surface.h",
        "d3d11_surface.h": ROOT / "src/d3d11_surface.h",
        "iosurface_desktop.h": ROOT / "src/iosurface_desktop.h",
        "gpu_surface.rs": ROOT / "src/gpu_surface.rs",
        "hbb-common-interactive.patch": ROOT / "patches/hbb-common-interactive.patch",
        "rustdesk-1.5.4-interactive.patch": ROOT / "patches/rustdesk-1.5.4-interactive.patch",
        "rustdesk-1.5.4-gamepad.patch": ROOT / "patches/rustdesk-1.5.4-gamepad.patch",
        "rustdesk-1.5.4-mobile.patch": ROOT / "patches/rustdesk-1.5.4-mobile.patch",
        "hbb-common-direct-ice.patch": ROOT / "patches/hbb-common-direct-ice.patch",
        "webrtc-util-udp-device.patch": ROOT / "patches/webrtc-util-udp-device.patch",
        "webrtc-ice-stun.patch": ROOT / "patches/webrtc-ice-stun.patch",
        "webrtc-direct-repair.patch": ROOT / "patches/webrtc-direct-repair.patch",
    }
    for name in ("native-ui.txt", "Flutter-BSD.txt", "WiX-MS-RL.txt", "AppImage-runtime-MIT.txt", "aom.txt",
                 "libvpx.txt", "libyuv.txt", "opus.txt", "FFmpeg-LGPL-2.1.txt",
                 "FFmpeg-GPL-2.0.txt", "amd-amf.txt", "ffnvcodec.txt", "mfx-dispatch.txt"):
        sources[name] = PACKAGING / "licenses" / name
    return sources


def stage_licenses(directory):
    directory.mkdir(parents=True, exist_ok=True)
    for name, source in licenses().items():
        (directory / name).write_bytes(notice_bytes(source))


def notice_bytes(source):
    # Git for Windows may check out CRLF. Ship the same texts on every OS.
    return source.read_bytes().replace(b"\r\n", b"\n")


def check_payload(directory, key):
    expected = PINS[key]["files"]
    sidecar = directory / "sidecar"
    if {p.name for p in sidecar.iterdir()} != set(expected):
        raise ValueError("Unexpected sidecar directory contents")
    for name, checksum in expected.items():
        if digest(sidecar / name) != checksum:
            raise ValueError(f"Sidecar digest mismatch for {name}")
        print(key, name, checksum, flush=True)
    for name, source in licenses().items():
        if (directory / "licenses" / name).read_bytes() != notice_bytes(source):
            raise ValueError(f"Incorrect packaged license or notice: {name}")


def summarize(tag, directory, *, linux_only=False):
    version(tag)
    prefix = f"DirectDesk-{tag[1:]}-"
    expected = {"linux-x64.deb", "linux-x64.AppImage", "linux-x64-headless.tar.gz"}
    if not linux_only:
        expected.update({"windows-x64.msi", "windows-x64.exe", "macos-x64.dmg", "macos-arm64.dmg"})
    wanted = {prefix + suffix for suffix in expected}
    license_zip = directory / (prefix + "licenses.zip")
    checksum_file = directory / "SHA256SUMS.txt"
    actual = {p.name for p in directory.iterdir() if p not in (license_zip, checksum_file)}
    if actual != wanted:
        raise ValueError(f"Release inputs differ: missing={wanted - actual}, extra={actual - wanted}")
    if any((directory / name).stat().st_size == 0 for name in wanted):
        raise ValueError("Empty release asset")
    with zipfile.ZipFile(license_zip, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for name, path in sorted(licenses().items()):
            archive.writestr(name, notice_bytes(path))
    wanted.add(license_zip.name)
    checksum_file.write_bytes("".join(f"{digest(directory / n)}  {n}\n" for n in sorted(wanted)).encode())


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["check-tag", "summarize"])
    parser.add_argument("tag")
    parser.add_argument("--dir", type=Path, default=DIST)
    parser.add_argument("--linux-only", action="store_true")
    args = parser.parse_args()
    if args.command == "summarize":
        summarize(args.tag, args.dir, linux_only=args.linux_only)
    else:
        print("prerelease=" + str(bool(version(args.tag).group(4))).lower())
