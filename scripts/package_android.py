"""Build the DirectDesk Android ARM64 controller with the generated FRB bindings."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import zipfile

from release_files import DESKTOP, DIST, digest, licenses, notice_bytes, stage_licenses, version

ABI = "arm64-v8a"
TRIPLE = "aarch64-linux-android"
APP_ID = "org.directdesk.client"
FLUTTER = DESKTOP / "flutter"
ANDROID = FLUTTER / "android"


def verify(apk, tools, tag, build):
    subprocess.run([tools / "apksigner", "verify", apk], check=True)
    metadata = subprocess.check_output([tools / "aapt", "dump", "badging", apk], text=True)
    for item in (f"package: name='{APP_ID}'", f"versionCode='{build}'",
                 f"versionName='{tag[1:]}'", "application-label:'DirectDesk'",
                 "native-code: 'arm64-v8a'", "targetSdkVersion:'36'"):
        if item not in metadata:
            raise ValueError(f"Missing APK attribute {item}")
    if "application-debuggable" in metadata:
        raise ValueError("APK should be a release build")
    with zipfile.ZipFile(apk) as archive:
        libs = {name for name in archive.namelist() if name.startswith("lib/")}
        for name in ("libapp.so", "libflutter.so", "librustdesk.so", "libc++_shared.so"):
            if f"lib/{ABI}/{name}" not in libs:
                raise ValueError(f"Missing {name}")
        for path in libs:
            if not path.startswith(f"lib/{ABI}/"):
                raise ValueError("Unexpected ABI")
            with archive.open(path) as library:
                header = library.read(20)
                if not header.startswith(b"\x7fELF\x02\x01") or header[18:20] != b"\xb7\x00":
                    raise ValueError(f"Not an ARM64 shared library: {path}")
        for name, source in licenses().items():
            if archive.read(f"assets/directdesk/licenses/{name}") != notice_bytes(source):
                raise ValueError(f"Incorrect APK notice: {name}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("tag")
    parser.add_argument("--build", type=int, required=True)
    parser.add_argument("--test-signing", action="store_true")
    parser.add_argument("--output", type=Path, default=DIST)
    args = parser.parse_args()
    release = version(args.tag)
    if args.test_signing and not release.group(4):
        parser.error("test signing requires a prerelease tag")
    if not 1 <= args.build <= 2100000000:
        parser.error("invalid versionCode")
    if not args.test_signing and not (ANDROID / "key.properties").is_file():
        parser.error("configure a release keystore or use --test-signing for a prerelease")
    sdk = Path(os.environ["ANDROID_HOME"]).resolve()
    ndk = sdk / "ndk/28.2.13676358"
    llvm = ndk / "toolchains/llvm/prebuilt/linux-x86_64"
    env = os.environ.copy()
    env.update(ANDROID_NDK_HOME=str(ndk), ANDROID_NDK_ROOT=str(ndk), ANDROID_NDK=str(ndk))
    env.setdefault("BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android",
                   f"--target=aarch64-linux-android21 --sysroot={llvm}/sysroot "
                   f"-resource-dir={llvm}/lib/clang/19 -isystem {llvm}/sysroot/usr/include/aarch64-linux-android "
                   f"-isystem {llvm}/sysroot/usr/include")
    for name in ("C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "CPATH"):
        env.pop(name, None)
    target = Path(env.get("CARGO_TARGET_DIR", DESKTOP / "target")).resolve()
    env["CARGO_TARGET_DIR"] = str(target)
    subprocess.run(["cargo", "ndk", "--platform", "21", "--target", TRIPLE, "build",
                    "--locked", "--release", "--features", "flutter,hwcodec", "--lib"],
                   cwd=DESKTOP, env=env, check=True)
    libs = ANDROID / "app/src/main/jniLibs" / ABI
    libs.mkdir(parents=True, exist_ok=True)
    shutil.copy2(target / TRIPLE / "release/liblibrustdesk.so", libs / "librustdesk.so")
    shutil.copy2(llvm / "sysroot/usr/lib/aarch64-linux-android/libc++_shared.so", libs)
    stage_licenses(ANDROID / "app/src/main/assets/directdesk/licenses")
    flutter = Path(shutil.which("flutter")).resolve().parents[1]
    (ANDROID / "local.properties").write_text(
        f"sdk.dir={sdk}\nflutter.sdk={flutter}\nflutter.versionCode={args.build}\n"
        f"flutter.versionName={args.tag[1:]}\nflutter.buildMode=release\n", encoding="utf-8")
    # R8 and release lint can exceed the upstream desktop project's 1 GiB
    # heap. Limit workers as well on workstations with many logical cores.
    cmd = ["gradle", "--no-daemon", "--max-workers=4", "-Dorg.gradle.jvmargs=-Xmx4096m",
           "-Ptarget-platform=android-arm64", "-Ptarget=lib/main.dart"]
    if args.test_signing:
        cmd.append("-PdirectdeskTestSigning=true")
    subprocess.run([*cmd, ":app:assembleRelease"], cwd=ANDROID, env=env, check=True)
    apk = FLUTTER / "build/app/outputs/apk/release/app-release.apk"
    verify(apk, sdk / "build-tools/36.0.0", args.tag, args.build)
    args.output.mkdir(parents=True, exist_ok=True)
    suffix = "-test" if args.test_signing else ""
    out = args.output / f"DirectDesk-{args.tag[1:]}-android-arm64{suffix}.apk"
    shutil.copy2(apk, out)
    print(digest(out), out.name)


if __name__ == "__main__":
    main()
