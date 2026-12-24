"""Build the locked upstream Flutter desktop and check the actual bundle."""
import os
from pathlib import Path
import platform
import shutil
import subprocess


def run(*args, cwd=None, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def main(src=None, stage=None, features="flutter"):
    src = src or Path(__file__).resolve().parents[1] / "upstream/rustdesk"
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=src, text=True).strip() != "244a2dc3e66453747902824b618f5a73dfd17d80":
        raise RuntimeError("RustDesk source differs from M0 release")
    target = {"Windows": "windows", "Linux": "linux", "Darwin": "macos"}[platform.system()]
    ui = src / "flutter"
    flutter = shutil.which("flutter")
    if not flutter:
        raise RuntimeError("Flutter 3.24.5 must be on PATH")
    run(flutter, "pub", "get", "--enforce-lockfile", cwd=ui)
    if stage:
        run(flutter, "analyze", "--no-pub", "lib/directlink", "test/directlink_models_test.dart", cwd=ui)
    cargo_env = os.environ.copy()
    if not cargo_env.get("DIRECTDESK_RELEASE_TAG"):
        cargo_env.pop("DIRECTDESK_RELEASE_TAG", None)
    cargo_env["CARGO_TARGET_DIR"] = str(src / "target")
    if target == "macos":
        cargo_env["MACOSX_DEPLOYMENT_TARGET"] = "10.14"
    if target == "windows":
        # build.py builds this workspace member separately before it assembles the bundle.
        run("cargo", "build", "--locked", "--release", "-p", "dylib_virtual_display", cwd=src, env=cargo_env)
    run("cargo", "build", "--locked", "--lib", "--release", "--features", features, cwd=src, env=cargo_env)
    if stage and target == "windows":
        shutil.copyfile(src / "src/version.rs", src.parent / "windows-version.rs")
    if target == "macos":
        run("cargo", "build", "--locked", "--bin", "service", "--release", "--features", features, cwd=src, env=cargo_env)
        shutil.copy2(src / "target/release/liblibrustdesk.dylib", src / "target/release/librustdesk.dylib")
        cargo_env.update(FLUTTER_XCODE_ARCHS=platform.machine(), FLUTTER_XCODE_ONLY_ACTIVE_ARCH="YES")
    if target == "linux":
        # Same Dart FFI workaround as build.py::ffi_bindgen_function_refactor.
        gen = ui / "lib/generated_bridge.dart"
        gen.write_text(gen.read_text().replace("ffi.NativeFunction<ffi.Bool Function(DartPort",
                                               "ffi.NativeFunction<ffi.Uint8 Function(DartPort"))
    flags = []
    if stage:
        root = Path(__file__).resolve().parents[1]
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        flags.append(f"--dart-define=DIRECTDESK_REVISION={revision}")
        if tag := os.environ.get("DIRECTDESK_RELEASE_TAG"):
            from release_files import version
            flags.append("--build-name=" + ".".join(version(tag).groups()[:3]))
    run(flutter, "build", target, "--release", "--no-pub", *flags, cwd=ui, env=cargo_env)
    if target == "windows":
        bundle = ui / "build/windows/x64/runner/Release"
        shutil.copy2(src / "target/release/dylib_virtual_display.dll", bundle)
        outputs = [bundle / name for name in ("rustdesk.exe", "librustdesk.dll", "dylib_virtual_display.dll")]
    elif target == "linux":
        bundle = ui / "build/linux/x64/release/bundle"
        outputs = [bundle / "rustdesk", bundle / "lib/librustdesk.so"]
    else:
        bundle = ui / "build/macos/Build/Products/Release/RustDesk.app/Contents"
        shutil.copy2(src / "target/release/service", bundle / "MacOS")
        outputs = [bundle / "MacOS/RustDesk", *bundle.rglob("liblibrustdesk.dylib")]
        if len(outputs) < 2:
            raise RuntimeError("missing embedded RustDesk library")
    if stage:
        resources = bundle / "Resources" if target == "macos" else bundle
        work_dir = bundle.parent.parent if target == "macos" else bundle.parent
        stage(resources / "sidecar", work_dir=work_dir, cache_dir=root / "build/sidecar-cache")
        if target == "macos":
            run("codesign", "--force", "--sign", "-", str(bundle / "MacOS/service"))
            run("codesign", "--force", "--preserve-metadata=entitlements", "--sign", "-", str(bundle.parent))
            run("codesign", "--verify", "--deep", "--strict", str(bundle.parent))
    for output in outputs:
        if not output.is_file() or not output.stat().st_size:
            raise RuntimeError(f"missing output {output.name}")
        print("built", target, output.name, output.stat().st_size)


if __name__ == "__main__":
    main()
