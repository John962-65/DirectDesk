"""Exercise a pair of synthetic guest installers on a clean Windows runner."""
import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from configure_id_msi import INSTALL, customize

SERVERS = ("test.invalid:22116", "updated.invalid:22116")


def profile(server):
    return {"server": server, "key": base64.b64encode(bytes(range(32))).decode()}


def prepare(source, output):
    original, = source.glob("DirectDesk-*-windows-x64.msi")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temporary:
        settings = Path(temporary) / "test.json"
        for index, server in enumerate(SERVERS):
            settings.write_text(json.dumps(profile(server)), encoding="ascii")
            customize(original, settings, output / f"guest-{index}.msi")


def msiexec(action, package, *properties):
    with tempfile.TemporaryDirectory() as temporary:
        log = Path(temporary) / "installer.log"
        result = subprocess.run(["msiexec.exe", action, package, "/qn", "/norestart", "/l*v", log,
                                 *properties], timeout=180)
        if result.returncode:
            data = log.read_bytes() if log.exists() else b""
            text = data.decode("utf-16" if data.startswith(b"\xff\xfe") else "utf-8", errors="replace")
            # Installer logs include machine data and property values. Report only the failure site.
            errors = re.findall(r"DEBUG: Error (\d+)", text)
            failed = re.findall(r"Action ended [\d:]+: (\w+)\. Return value 3", text)
            raise RuntimeError(f"msiexec {action} returned {result.returncode}, errors {errors}, actions {failed}")
        print(f"msiexec {action} {package.name} succeeded", flush=True)


def installed_directory():
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, INSTALL, 0,
                            winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
            return json.loads(winreg.QueryValueEx(key, "IdDirectory")[0])
    except FileNotFoundError:
        return None


def service_absent():
    result = subprocess.run(["sc.exe", "query", "DirectDesk"], capture_output=True, timeout=15)
    return result.returncode == 1060


def install(fixtures):
    if os.name != "nt" or not service_absent() or installed_directory() is not None:
        raise RuntimeError("Use a clean Windows runner without an existing DirectDesk installation")
    with tempfile.TemporaryDirectory() as admin:
        msiexec("/a", fixtures / "guest-0.msi", f"TARGETDIR={admin}")
    installed = None
    try:
        for index, server in enumerate(SERVERS):
            package = fixtures / f"guest-{index}.msi"
            msiexec("/i", package)
            installed = package
            if installed_directory() != profile(server) or service_absent():
                raise RuntimeError("Guest installation did not configure the directory and service")
        msiexec("/fa", installed)
        if installed_directory() != profile(SERVERS[-1]):
            raise RuntimeError("Guest repair lost the configured directory")
    finally:
        if installed is not None:
            msiexec("/x", installed)
    if installed_directory() is not None or not service_absent():
        raise RuntimeError("Guest uninstall left a directory value or service")
    print("Guest installation, upgrade, repair and cleanup verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--prepare-from", type=Path)
    mode.add_argument("--install", action="store_true")
    args = parser.parse_args()
    if args.install:
        install(args.fixtures.resolve())
    else:
        prepare(args.prepare_from, args.fixtures)
