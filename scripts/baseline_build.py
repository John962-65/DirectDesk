"""Build the locked upstream Flutter desktop and check the actual bundle."""
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys


def run(*args, cwd=None, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def main():
    src = Path(__file__).resolve().parents[1] / "upstream/rustdesk"
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=src, text=True).strip() != "244a2dc3e66453747902824b618f5a73dfd17d80":
        raise RuntimeError("RustDesk source differs from M0 release")
    target = {"Windows": "windows", "Linux": "linux", "Darwin": "macos"}[platform.system()]
    ui = src / "flutter"
    flutter = shutil.which("flutter")
    if not flutter:
        raise RuntimeError("Flutter 3.24.5 must be on PATH")
    run(flutter, "pub", "get", "--enforce-lockfile", cwd=ui)
    cargo_env = os.environ.copy()
    cargo_env["CARGO_TARGET_DIR"] = str(src / "target")
    if target == "macos":
        cargo_env["MACOSX_DEPLOYMENT_TARGET"] = "10.14"
    run("cargo", "build", "--locked", "--lib", "--release", "--features", "flutter", cwd=src, env=cargo_env)
    if target == "macos":
        run("cargo", "build", "--locked", "--bin", "service", "--release", "--features", "flutter", cwd=src, env=cargo_env)
        shutil.copy2(src / "target/release/liblibrustdesk.dylib", src / "target/release/librustdesk.dylib")
        cargo_env.update(FLUTTER_XCODE_ARCHS=platform.machine(), FLUTTER_XCODE_ONLY_ACTIVE_ARCH="YES")
    if target == "linux":
        # Same Dart FFI workaround as build.py::ffi_bindgen_function_refactor.
        gen = ui / "lib/generated_bridge.dart"
        gen.write_text(gen.read_text().replace("ffi.NativeFunction<ffi.Bool Function(DartPort",
                                               "ffi.NativeFunction<ffi.Uint8 Function(DartPort"))
    run(flutter, "build", target, "--release", cwd=ui, env=cargo_env)
    if target == "windows":
        bundle = ui / "build/windows/x64/runner/Release"
        shutil.copy2(src / "target/release/deps/dylib_virtual_display.dll", bundle)
        outputs = [bundle / "rustdesk.exe", bundle / "librustdesk.dll"]
    elif target == "linux":
        bundle = ui / "build/linux/x64/release/bundle"
        outputs = [bundle / "rustdesk", bundle / "lib/librustdesk.so"]
    else:
        bundle = ui / "build/macos/Build/Products/Release/RustDesk.app/Contents"
        shutil.copy2(src / "target/release/service", bundle / "MacOS")
        outputs = [bundle / "MacOS/RustDesk", *bundle.rglob("liblibrustdesk.dylib")]
        if len(outputs) < 2:
            raise RuntimeError("missing embedded RustDesk library")
    for output in outputs:
        if not output.is_file() or not output.stat().st_size:
            raise RuntimeError(f"missing output {output.name}")
        print("built", target, output.name, output.stat().st_size)


if __name__ == "__main__":
    main()
