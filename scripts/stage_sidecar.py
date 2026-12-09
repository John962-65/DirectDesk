"""Install exactly the verified EasyTier 2.6.4 pair beside the DirectDesk executable."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import tempfile
import zipfile

VENDOR = Path(__file__).resolve().parents[1] / "vendor/easytier"


def target():
    system = {"Linux": "linux", "Windows": "win32", "Darwin": "darwin"}[platform.system()]
    arch = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}[platform.machine().lower()]
    return f"{system}-{arch}"


def verify(contents, expected):
    if hashlib.sha256(contents).hexdigest() != expected:
        raise ValueError("EasyTier digest mismatch")


def stage(destination, key=None):
    pins = json.loads((VENDOR / "pins.json").read_text())[key or target()]
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as scratch:
        tmp = Path(scratch)
        if "archive" in pins:
            archive = VENDOR / pins["archive"]
            prefix = ""
        else:
            directory = pins["directory"]
            prefix = directory + "/"
            archive = tmp / "release.zip"
            subprocess.run(["curl", "--disable", "--fail", "--silent", "--show-error", "--location",
                            "--proto", "=https", "--proto-redir", "=https", "--retry", "3", "-o", str(archive),
                            f"https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/{directory}-v2.6.4.zip"], check=True)
        verify(archive.read_bytes(), pins["sha256"])
        with zipfile.ZipFile(archive) as z:
            for name, digest in pins["files"].items():
                data = z.read(prefix + name)
                verify(data, digest)
                file = tmp / name
                file.write_bytes(data)
                file.chmod(0o755)
        for name in pins["files"]:
            os.replace(tmp / name, destination / name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("destination", type=Path)
    parser.add_argument("--target")
    args = parser.parse_args()
    stage(args.destination, args.target)
