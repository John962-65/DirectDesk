"""Materialize the locked RustDesk sources in build/ without editing the upstream submodule."""
from pathlib import Path
import argparse
import hashlib
import shutil
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM = ROOT / "upstream/rustdesk"
DESKTOP = ROOT / "build/rustdesk"
REV = "244a2dc3e66453747902824b618f5a73dfd17d80"


def git(cwd, *args):
    return subprocess.check_output(["git", *args], cwd=cwd, encoding="utf-8").strip()


def checkout(source, destination, rev):
    if git(source, "rev-parse", "HEAD") != rev:
        raise RuntimeError("Run git submodule update --init --recursive")
    if not (destination / ".git").exists():
        destination.parent.mkdir(parents=True, exist_ok=True)
        git(ROOT, "clone", "--quiet", "--local", "--no-checkout", str(source), str(destination))
        git(destination, "config", "core.autocrlf", "false")
        git(destination, "checkout", "--quiet", "--detach", rev)
    if git(destination, "rev-parse", "HEAD") != rev:
        raise RuntimeError("Unexpected revision in generated build tree")


def prepare_codec():
    """Materialize Cargo's former git dependency and apply the NV12 fast path."""
    codec = ROOT / "build/hwcodec"
    revision = "ec38ebaf2454269d4c5668a57e3813c6e5541be7"
    external = "8903740a1f47884906a6e347ad3d8d56304d9771"
    if not (codec / ".git").exists():
        codec.mkdir(parents=True, exist_ok=True)
        git(codec, "init", "--quiet")
    if not git(codec, "rev-list", "--all", "-1") and not (codec / "Cargo.toml").exists():
        git(codec, "fetch", "--no-tags", "--depth=1", "https://github.com/rustdesk-org/hwcodec.git", revision)
        git(codec, "checkout", "--quiet", "--detach", revision)
    if git(codec, "rev-parse", "HEAD") != revision or git(codec, "rev-parse", "HEAD:externals") != external:
        raise RuntimeError("Unexpected hwcodec source")
    if not (codec / "externals/.git").exists():
        git(codec, "submodule", "update", "--init", "--depth=1", "externals")
    if git(codec / "externals", "rev-parse", "HEAD") != external:
        raise RuntimeError("Unexpected hwcodec externals")
    patch = ROOT / "patches/hwcodec-0.8.0-low-latency.patch"
    git(codec, "restore", "--source=HEAD", "--", "build.rs", "src/ffmpeg_ram/decode.rs",
        "src/ffmpeg_ram/encode.rs",
        "cpp/common/ffmpeg_ffi.h", "cpp/ffmpeg_ram/ffmpeg_ram_encode.cpp",
        "cpp/ffmpeg_ram/ffmpeg_ram_decode.cpp")
    surfaces = codec / "src/ffmpeg_ram/decode"
    surfaces.mkdir(exist_ok=True)
    shutil.copyfile(ROOT / "src/gpu_surface.rs", surfaces / "gpu_surface.rs")
    for header in ("vaapi_desktop.h", "cuda_readback.h", "cuda_capture.h", "desktop_surface.h",
                   "d3d11_surface.h", "iosurface_desktop.h"):
        shutil.copyfile(ROOT / "src" / header, codec / "cpp/ffmpeg_ram" / header)
    git(codec, "apply", "--whitespace=nowarn", str(patch))
    git(codec, "apply", "--whitespace=nowarn", str(ROOT / "patches/hwcodec-0.8.0-surfaces.patch"))


def prepare_webrtc():
    """Use the same pinned WebRTC tree for Cargo's git and registry dependencies."""
    source = ROOT / "build/webrtc"
    revision = "49c89bd8d30e6e62e4c1a96cee38fdc11f79ef63"
    if not (source / ".git").exists():
        source.mkdir(parents=True, exist_ok=True)
        git(source, "init", "--quiet")
        git(source, "config", "core.autocrlf", "false")
    if not git(source, "rev-list", "--all", "-1"):
        git(source, "fetch", "--no-tags", "--depth=1", "https://github.com/rustdesk-org/webrtc.git", revision)
        git(source, "checkout", "--quiet", "--detach", revision)
    if git(source, "rev-parse", "HEAD") != revision:
        raise RuntimeError("Unexpected WebRTC source")
    git(source, "restore", "--source=HEAD", "--", "util/Cargo.toml", "util/src/vnet/net.rs",
        "ice/Cargo.toml", "ice/src/agent/agent_gather.rs", "ice/src/agent/agent_internal.rs",
        "ice/src/agent/mod.rs", "ice/src/candidate/candidate_base.rs",
        "ice/src/agent/agent_selector.rs", "ice/src/candidate/mod.rs", "ice/src/util/mod.rs",
        "sctp/src/association/association_internal.rs", "sctp/src/association/mod.rs",
        "sctp/src/chunk/chunk_payload_data.rs", "sctp/src/timer/rtx_timer.rs",
        "webrtc/Cargo.toml", "webrtc/src/api/setting_engine/mod.rs", "webrtc/src/sctp_transport/mod.rs")
    for patch in ("webrtc-util-udp-device.patch", "webrtc-ice-stun.patch", "webrtc-direct-repair.patch"):
        git(source, "apply", "--whitespace=nowarn", str(ROOT / "patches" / patch))
    for module in ("mapping.rs", "rendezvous.rs"):
        shutil.copyfile(ROOT / "src/transport" / module, source / "util/src/vnet/net" / module)
    transport = source / "webrtc/src/sctp_transport"
    (transport / "repair").mkdir(exist_ok=True)
    shutil.copyfile(ROOT / "src/transport/repair.rs", transport / "repair.rs")
    shutil.copyfile(ROOT / "src/transport/loss.rs", transport / "repair/loss.rs")


def prepare_desktop_drop():
    """Patch a private copy of the archive pinned by RustDesk's Flutter lockfile."""
    build = ROOT / "build"
    package = build / "desktop_drop"
    archive = build / "desktop_drop-0.4.4.tar.gz"
    sha = "d55a010fe46c8e8fcff4ea4b451a9ff84a162217bdb3b2a0aa1479776205e15d"
    if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != sha:
        subprocess.run(["curl", "--disable", "--fail", "--silent", "--show-error", "--location",
                        "--proto", "=https", "--proto-redir", "=https", "--retry", "3",
                        "-o", archive, f"https://pub.dev/api/archives/{archive.name}"], check=True)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != sha:
        raise RuntimeError("Unexpected desktop_drop source")
    if package.exists():
        shutil.rmtree(package)
    with tarfile.open(archive) as source:
        source.extractall(package, filter="data")
    git(ROOT, "apply", "--directory=build/desktop_drop", "--whitespace=nowarn",
        str(ROOT / "patches/desktop-drop-0.4.4.patch"))
    for native in ("linux/edge_drop.h", "windows/edge_drop.h", "macos/Classes/EdgeDrop.swift"):
        shutil.copyfile(ROOT / "src/cross_drop" / native, package / native)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mobile", action="store_true", help="Prepare the Flutter mobile client")
    args = parser.parse_args()
    prepare_codec()
    prepare_webrtc()
    if args.mobile:
        prepare_desktop_drop()
    # Keep the accepted core-v0.2.0 base immutable and apply the protocol extension locally.
    core = ROOT / "build/directlink"
    checkout(ROOT / "upstream/directlink", core, "be56eb8113f421365843c9314fe7324ab55dc128")
    core_patches = [ROOT / f"patches/directlink-core-v0.2.0-{name}.patch" for name in ("m4", "routes", "campus", "child-wait", "wake", "proxy", "ice", "owner", "id-lease", "profile")]
    paths = sorted({line.split(" b/", 1)[1] for patch in core_patches
                    for line in patch.read_text(encoding="utf-8").splitlines()
                    if line.startswith("diff --git ")})
    tracked = git(core, "ls-files", "--", *paths).splitlines()
    git(core, "restore", "--source=HEAD", "--", *tracked)
    for name in set(paths) - set(tracked):
        (core / name).unlink(missing_ok=True)
    for patch in core_patches:
        git(core, "apply", "--whitespace=nowarn", str(patch))
    pcp = core / "crates/directlink-core/src/discovery/pcp"
    pcp.mkdir(exist_ok=True)
    shutil.copyfile(ROOT / "src/transport/nat_pmp.rs", pcp / "nat_pmp.rs")
    # All three embedded crates share DirectDesk's resolution and unit-test targets.
    (core / "Cargo.toml").unlink(missing_ok=True)
    checkout(UPSTREAM, DESKTOP, REV)
    common = "libs/hbb_common"
    checkout(UPSTREAM / common, DESKTOP / common, git(UPSTREAM, "rev-parse", f"HEAD:{common}"))
    # The upstream application name also names the service, IPC endpoint and profile.
    name_file = Path("src/config.rs")
    # The source submodule can have CRLF checkout on Windows. The generated tree and patches use LF.
    config = (UPSTREAM / common / name_file).read_bytes().replace(b"\r\n", b"\n")
    old = b'RwLock::new("RustDesk".to_owned())'
    if config.count(old) != 1:
        raise RuntimeError("Unexpected upstream application name")
    (DESKTOP / common / name_file).write_bytes(config.replace(old, b'RwLock::new("DirectDesk".to_owned())'))
    git(DESKTOP / common, "restore", "--source=HEAD", "--", "src/webrtc.rs", "src/stream.rs", "src/tcp.rs", "src/lib.rs")
    git(DESKTOP / common, "apply", "--whitespace=nowarn", str(ROOT / "patches/hbb-common-direct-ice.patch"))
    git(DESKTOP / common, "apply", "--whitespace=nowarn", str(ROOT / "patches/hbb-common-id-directory.patch"))
    git(DESKTOP / common, "apply", "--whitespace=nowarn", str(ROOT / "patches/hbb-common-desktop.patch"))
    # Restore only the tracked files this overlay replaces. Generated FRB and build caches survive.
    git(DESKTOP / common, "apply", "--whitespace=nowarn", str(ROOT / "patches/hbb-common-interactive.patch"))
    desktop_patches = [ROOT / f"patches/rustdesk-1.5.4-{name}.patch"
                       for name in ("directlink", "cross-screen", "lan-screen", "native", "recovery", "motion", "latency", "workspace", "interactive", "gamepad")]
    if args.mobile:
        desktop_patches.append(ROOT / "patches/rustdesk-1.5.4-mobile.patch")
    paths = sorted({line.split(" b/", 1)[1] for patch in desktop_patches
                    for line in patch.read_text(encoding="utf-8").splitlines()
                    if line.startswith("diff --git ")})
    git(DESKTOP, "restore", "--source=HEAD", "--", *paths)
    for patch in desktop_patches:
        git(DESKTOP, "apply", "--whitespace=nowarn", str(patch))
    manifest = git(UPSTREAM, "show", "HEAD:Cargo.toml")
    manifest = (manifest[:manifest.index("[workspace]")] +
                manifest[manifest.index("[package.metadata.winres]"):manifest.index("[profile.release]")])
    manifest = manifest.replace('rust-version = "1.75"', 'rust-version = "1.89"')
    # RustDesk 1.5.4 gates its session engine together with its Dart transport.
    # Keep the shared engine in both builds, and activate FRB only for mobile.
    manifest = manifest.replace('flutter = ["flutter_rust_bridge"]',
                                'session-ui = []\nnative = ["session-ui"]\n'
                                'flutter = ["session-ui", "flutter_rust_bridge"]')
    if not args.mobile:
        manifest = manifest.replace('crate-type = ["cdylib", "staticlib", "rlib"]',
                                    'crate-type = ["rlib"]')
    for name in git(DESKTOP, "ls-files", "src/*.rs").splitlines():
        path = DESKTOP / name
        data = path.read_bytes()
        updated = data.replace(b'feature = "flutter"', b'feature = "session-ui"')
        if data != updated:
            path.write_bytes(updated)
    desktop_deps = '[target.\'cfg(not(any(target_os = "android", target_os = "ios")))\'.dependencies]'
    manifest = manifest.replace(desktop_deps, desktop_deps + '\ndirectlink-bridge.workspace = true\ndirectlink-core.workspace = true\ndirectlink-platform.workspace = true')
    manifest = manifest.replace(desktop_deps, desktop_deps + """
if-addrs = "=0.14.0"
snow = { version = "=0.10.3", default-features = false, features = ["ring-accelerated"] }
zeroize = "1"
tempfile = "3"
dirs-next = "2"
socket2 = "0.6"
""")
    manifest = manifest.replace('uuid = { version = "1.3"', 'uuid = { version = "=1.29.3"')
    manifest = manifest.replace('ctrlc = "3.2"', 'ctrlc = { version = "3.2", features = ["termination"] }')
    windows = '[target.\'cfg(target_os = "windows")\'.dependencies]'
    manifest = manifest.replace(windows, windows + '\nvigem-client = "=0.1.4"')
    linux = '[target.\'cfg(target_os = "linux")\'.dependencies]'
    manifest = manifest.replace(linux, linux + """
screen-x11 = { package = "x11rb", version = "0.13", features = ["xtest", "xfixes"] }
ashpd = { version = "=0.9.3", default-features = false, features = ["tokio"] }
reis = { version = "=0.4.0", features = ["tokio"] }""")
    manifest = manifest.replace('winapi = { version = "0.3", features = [\n', 'clipboard-win = "5.5"\nwinapi = { version = "0.3", features = [\n    "winsock2",\n', 1)
    (DESKTOP / "Cargo.toml").write_text(manifest + "\n", encoding="utf-8")
    for name in ("linux_texture.cc", "test_linux_texture.cc"):
        shutil.copyfile(ROOT / "src" / name, DESKTOP / "flutter/linux" / name)
    for name in ("video_pipeline.rs", "linux_texture.rs", "native.rs"):
        shutil.copyfile(ROOT / "src" / name, DESKTOP / "src" / name)
    shutil.copyfile(ROOT / "src/x11_pipeline.rs", DESKTOP / "src/server/video_service/x11_pipeline.rs")
    shutil.copyfile(ROOT / "src/nv12.rs", DESKTOP / "libs/scrap/src/nv12.rs")
    shutil.copyfile(ROOT / "src/video_locality.rs", DESKTOP / "libs/scrap/src/video_locality.rs")
    shutil.copyfile(ROOT / "src/x11_damage.rs", DESKTOP / "libs/scrap/src/x11/damage.rs")
    for layer in ("src/directlink", "flutter/lib/directlink") if args.mobile else ("src/directlink",):
        # These two directories are wholly owned by the overlay.
        if (DESKTOP / layer).exists():
            shutil.rmtree(DESKTOP / layer)
        shutil.copytree(ROOT / layer, DESKTOP / layer)
    overlay_tests = ROOT / "flutter/test"
    if args.mobile and overlay_tests.exists():
        shutil.copytree(overlay_tests, DESKTOP / "flutter/test", dirs_exist_ok=True)


if __name__ == "__main__":
    main()
