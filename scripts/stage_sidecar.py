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


def installed(destination, files):
    if destination.is_symlink():
        raise ValueError("Unexpected sidecar directory link")
    if not destination.exists():
        return False
    if any(p.name not in files or p.is_symlink() or not p.is_file()
           for p in destination.iterdir()):
        raise ValueError("Unexpected sidecar directory contents")
    return all((destination / name).is_file() and os.access(destination / name, os.X_OK)
               and hashlib.sha256((destination / name).read_bytes()).hexdigest() == digest
               for name, digest in files.items())


def write_verified(file, data, digest):
    verify(data, digest)
    file.write_bytes(data)
    file.chmod(0o755)


def extract(ready, pins):
    if "archive" in pins:
        archive = VENDOR / pins["archive"]
        prefix = ""
    else:
        directory = pins["directory"]
        prefix = directory + "/"
        archive = ready.parent / "release.zip"
        subprocess.run(["curl", "--disable", "--fail", "--silent", "--show-error", "--location",
                        "--proto", "=https", "--proto-redir", "=https", "--retry", "3",
                        "--connect-timeout", "15", "--max-time", "120", "--retry-max-time", "180",
                        "-o", str(archive),
                        f"https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/{directory}-v2.6.4.zip"], check=True)
    verify(archive.read_bytes(), pins["sha256"])
    with zipfile.ZipFile(archive) as z:
        for name, digest in pins["files"].items():
            try:
                data = z.read(prefix + name)
            except KeyError as error:
                raise ValueError(f"EasyTier archive is missing {name}") from error
            write_verified(ready / name, data, digest)


def stage(destination, key=None, *, work_dir=None, cache_dir=None):
    key = key or target()
    pins = json.loads((VENDOR / "pins.json").read_text())[key]
    files = pins["files"]
    destination.parent.mkdir(parents=True, exist_ok=True)
    if installed(destination, files):
        return

    # Keep downloads and intermediate files outside the entire application.
    with tempfile.TemporaryDirectory(dir=work_dir or destination.parent) as scratch:
        tmp = Path(scratch)
        ready = tmp / "verified"
        ready.mkdir()
        ready.chmod(0o755)
        if cache_dir is None:
            extract(ready, pins)
        else:
            # Flutter deletes its previous bundle during build. Verify the persistent
            # pair first and recheck the copied bytes before installing them.
            cached = cache_dir / key
            stage(cached, key)
            for name, digest in files.items():
                write_verified(ready / name, (cached / name).read_bytes(), digest)

        previous = tmp / "previous"
        try:
            if destination.exists():
                os.replace(destination, previous)
            os.replace(ready, destination)
        except BaseException as error:
            # An overlapping build can win the rename. Only accept a matching pair.
            if isinstance(error, OSError) and installed(destination, files):
                return
            if previous.exists() and not destination.exists():
                os.replace(previous, destination)
            raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("destination", type=Path)
    parser.add_argument("--target")
    args = parser.parse_args()
    stage(args.destination, args.target)
