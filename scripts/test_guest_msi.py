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
    settings = {"server": server, "key": base64.b64encode(bytes(range(32))).decode()}
    if server == SERVERS[1]:
        settings["relay"] = "first.invalid:22117,second.invalid:22117,[2001:db8::1]:22117"
    return settings


def prepare(source, output):
    original, = source.glob("DirectDesk-*-windows-x64.msi")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temporary:
        settings = Path(temporary) / "test.json"
        for index, server in enumerate(SERVERS):
            settings.write_text(json.dumps(profile(server)), encoding="ascii")
            customize(original, settings, output / f"guest-{index}.msi")


def installer_failure(log, action, outcome):
    # Report only installer action identifiers and numeric errors. The raw log
    # contains machine data and registry properties.
    data = log.read_bytes() if log.exists() else b""
    text = data.decode("utf-16" if data.startswith(b"\xff\xfe") else "utf-8", errors="replace")
    errors = re.findall(r"DEBUG: Error (\d+)", text)
    failed = re.findall(r"Action ended [\d:]+: (\w+)\. Return value 3", text)
    started = re.findall(r"^Action start [\d:]+: (\w+)\.", text, re.MULTILINE)
    return RuntimeError(f"msiexec {action} {outcome}, errors {errors}, failed {failed}, last {started[-1:]}")


def msiexec(action, package, *properties):
    with tempfile.TemporaryDirectory() as temporary:
        log = Path(temporary) / "installer.log"
        print(f"Starting msiexec {action} {package.name}", flush=True)
        try:
            result = subprocess.run(
                ["msiexec.exe", action, package, "/qn", "/norestart", "/l*v!", log, *properties],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=180,
            )
        except subprocess.TimeoutExpired:
            raise installer_failure(log, action, "timed out") from None
        if result.returncode:
            raise installer_failure(log, action, f"returned {result.returncode}")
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
    if result.returncode not in (0, 1060):
        raise RuntimeError(f"Service query returned {result.returncode}")
    return result.returncode == 1060


STAGES = ("extract", "install", "upgrade", "repair", "uninstall")


def require_empty():
    if not service_absent() or installed_directory() is not None:
        raise RuntimeError("Expected a clean Windows runner without an existing DirectDesk installation")


def require_installed(index):
    if installed_directory() != profile(SERVERS[index]) or service_absent():
        raise RuntimeError("Guest directory or service did not match the installed fixture")


def run_stage(fixtures, stage):
    if os.name != "nt":
        raise RuntimeError("Use a clean Windows runner")
    first, updated = fixtures / "guest-0.msi", fixtures / "guest-1.msi"
    # Record the exact package only after msiexec succeeds. A later registry
    # assertion can fail, and the cleanup step still has to remove that package.
    receipt = fixtures / ".installed-msi"
    if stage == "extract":
        require_empty()
        with tempfile.TemporaryDirectory() as admin:
            msiexec("/a", first, f"TARGETDIR={admin}")
            if len(list(Path(admin).rglob("DirectDesk.exe"))) != 1:
                raise RuntimeError("Expected one extracted DirectDesk executable")
        require_empty()
    elif stage == "install":
        require_empty()
        msiexec("/i", first)
        receipt.write_text(first.name, encoding="ascii")
        require_installed(0)
    elif stage == "upgrade":
        require_installed(0)
        msiexec("/i", updated)
        receipt.write_text(updated.name, encoding="ascii")
        require_installed(1)
    elif stage == "repair":
        require_installed(1)
        msiexec("/fa", updated)
        require_installed(1)
    elif stage == "uninstall":
        name = receipt.read_text(encoding="ascii")
        if name not in (first.name, updated.name):
            raise RuntimeError("Unknown guest installation receipt")
        msiexec("/x", fixtures / name)
        require_empty()
        receipt.unlink()
    else:
        raise ValueError("Unknown installation stage")


def install(fixtures):
    run_stage(fixtures, "extract")
    try:
        for stage in ("install", "upgrade", "repair"):
            run_stage(fixtures, stage)
    finally:
        if (fixtures / ".installed-msi").is_file():
            run_stage(fixtures, "uninstall")
    print("Guest installation, upgrade, repair and cleanup verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--prepare-from", type=Path)
    mode.add_argument("--install", action="store_true")
    mode.add_argument("--stage", choices=STAGES)
    args = parser.parse_args()
    if args.stage:
        run_stage(args.fixtures.resolve(), args.stage)
    elif args.install:
        install(args.fixtures.resolve())
    else:
        prepare(args.prepare_from, args.fixtures)
