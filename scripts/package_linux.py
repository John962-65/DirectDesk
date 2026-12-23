"""Build and reopen the x64 Debian, Type 2 AppImage, and optional tunnel service packages."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

from release_files import DESKTOP, DIST, PACKAGING, ROOT, check_payload, digest, stage_licenses, version

PAYLOAD = Path("usr/lib/directdesk")
LINUX = PACKAGING / "linux"
RUNTIME_URL = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
RUNTIME_SHA256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
DEPENDS = ("init-system-helpers, libgtk-3-0t64 | libgtk-3-0, libxtst6, libxfixes3, "
           "libxdo3 | libxdo4, libxcb-randr0, libxcb-shm0, libxcb-shape0, libxcb-xfixes0, "
           "libasound2t64 | libasound2, libpulse0, libxkbcommon0, libgl1, libdrm2, "
           "libva2, libva-drm2, libva-x11-2, "
           "libgstreamer1.0-0, libgstreamer-plugins-base1.0-0, libayatana-appindicator3-1")


def run(*args, cwd=None, **kwargs):
    return subprocess.run(args, cwd=cwd, check=True, **kwargs)


def install(src, dst, mode=0o644):
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    dst.chmod(mode)


def package_modes(root):
    # The staging tree is private and contains only distribution files.
    # A restrictive builder umask must not leave installed assets owner-only.
    root.chmod(0o755)
    for item in root.rglob("*"):
        if item.is_symlink():
            continue
        item.chmod(0o755 if item.is_dir() or item.stat().st_mode & 0o100 else 0o644)


def check_desktop(tree, bundle):
    payload = tree / PAYLOAD
    check_payload(payload, "linux-x64")
    for installed, original in [("directdesk", "rustdesk"), ("lib/librustdesk.so", "lib/librustdesk.so"),
                                ("lib/libtexture_rgba_renderer_plugin.so", "lib/libtexture_rgba_renderer_plugin.so"),
                                ("data/flutter_assets/NOTICES.Z", "data/flutter_assets/NOTICES.Z")]:
        if digest(payload / installed) != digest(bundle / original):
            raise ValueError(f"Incorrect Linux package contents: {installed}")


def deb(work, tree, tag, out, bundle):
    control = tree / "DEBIAN"
    control.mkdir(mode=0o755)
    deb_version = tag[1:].replace("-", "~")
    (control / "control").write_text(
        f"Package: directdesk\nVersion: {deb_version}\nSection: net\nPriority: optional\n"
        f"Architecture: amd64\nMaintainer: DirectDesk contributors <John962-65@users.noreply.github.com>\n"
        f"Depends: {DEPENDS}\nHomepage: https://github.com/John962-65/DirectDesk\n"
        "Description: Remote desktop over a paired private network\n")
    for name in ("postinst", "prerm", "postrm"):
        install(LINUX / name, control / name, 0o755)
    unit = Path("lib/systemd/system/directdesk.service")
    install(LINUX / "directdesk.service", tree / unit)
    (tree / "usr/bin").mkdir(parents=True)
    (tree / "usr/bin/directdesk").symlink_to("../lib/directdesk/directdesk")
    doc = tree / "usr/share/doc/directdesk"
    doc.mkdir(parents=True)
    (doc / "copyright").symlink_to("../../../lib/directdesk/licenses/THIRD_PARTY_NOTICES.md")
    package_modes(tree)
    run("dpkg-deb", "--root-owner-group", "--build", tree, out)
    extracted = work / "debian-check"
    run("dpkg-deb", "--extract", out, extracted)
    check_desktop(extracted, bundle)
    if ((extracted / unit).read_bytes() != (LINUX / unit.name).read_bytes()
            or not (extracted / "usr/bin/directdesk").samefile(extracted / PAYLOAD / "directdesk")):
        raise ValueError("Debian service or executable link mismatch")


def appimage(work, app, out, bundle, runtime):
    if runtime is None:
        runtime = work / "runtime"
        run("curl", "--disable", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
            "--proto", "=https", "--proto-redir", "=https", "-o", runtime, RUNTIME_URL)
    if digest(runtime) != RUNTIME_SHA256:
        raise ValueError("Unexpected Type 2 runtime")
    install(LINUX / "AppRun", app / "AppRun", 0o755)
    install(LINUX / "directdesk.desktop", app / "directdesk.desktop")
    install(DESKTOP / "res/128x128@2x.png", app / "directdesk.png")
    (app / ".DirIcon").symlink_to("directdesk.png")
    package_modes(app)
    squash = work / "filesystem.squashfs"
    run("mksquashfs", app, squash, "-noappend", "-all-root", "-no-progress", "-processors", "2", "-comp", "gzip")
    with out.open("wb") as stream:
        for file in (runtime, squash):
            with file.open("rb") as src:
                shutil.copyfileobj(src, stream)
    out.chmod(0o755)
    run(out, "--appimage-extract", cwd=work, stdout=subprocess.DEVNULL)
    extracted = work / "squashfs-root"
    check_desktop(extracted, bundle)
    if (extracted / "AppRun").read_bytes() != (LINUX / "AppRun").read_bytes():
        raise ValueError("Unexpected AppImage launcher")


def headless(work, bundle, daemon, out):
    directory = work / "directdesk-headless"
    install(daemon, directory / "bin/directlinkd", 0o755)
    shutil.copytree(bundle / "sidecar", directory / "sidecar")
    install(ROOT / "upstream/directlink/scripts/install-linux.sh", directory / "install-linux.sh", 0o755)
    install(ROOT / "README.md", directory / "README.md")
    stage_licenses(directory / "licenses")
    package_modes(directory)
    with tarfile.open(out, "w:gz") as archive:
        archive.add(directory, arcname=directory.name)
    extracted = work / "headless-check"
    extracted.mkdir()
    run("tar", "-xzf", out, "-C", extracted)
    extracted /= directory.name
    check_payload(extracted, "linux-x64")
    if digest(extracted / "bin/directlinkd") != digest(daemon):
        raise ValueError("Unexpected headless daemon")
    run(extracted / "bin/directlinkd", "--version")
    run("bash", extracted / "install-linux.sh", "--dry-run", "--bin-dir", extracted / "bin",
        "--sidecar-dir", extracted / "sidecar", stdout=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("tag")
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--runtime", type=Path)
    parser.add_argument("--output", type=Path, default=DIST)
    args = parser.parse_args()
    version(args.tag)
    args.output.mkdir(parents=True, exist_ok=True)
    prefix = f"DirectDesk-{args.tag[1:]}-linux-x64"
    bundle = DESKTOP / "flutter/build/linux/x64/release/bundle"
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        work = Path(tmp).resolve()
        tree = work / "debian"
        payload = tree / PAYLOAD
        shutil.copytree(bundle, payload, symlinks=True)
        (payload / "rustdesk").rename(payload / "directdesk")
        stage_licenses(payload / "licenses")
        app = work / "AppDir"
        shutil.copytree(tree, app, symlinks=True)
        install(LINUX / "directdesk.desktop", tree / "usr/share/applications/directdesk.desktop")
        install(DESKTOP / "res/128x128@2x.png", tree / "usr/share/icons/hicolor/256x256/apps/directdesk.png")
        deb_file = work / (prefix + ".deb")
        image_file = work / (prefix + ".AppImage")
        server_file = work / (prefix + "-headless.tar.gz")
        deb(work, tree, args.tag, deb_file, bundle)
        appimage(work, app, image_file, bundle, args.runtime)
        headless(work, bundle, args.daemon, server_file)
        for file in (deb_file, image_file, server_file):
            file.replace(args.output / file.name)


if __name__ == "__main__":
    main()
