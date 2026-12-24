"""Configure an audited unsigned DirectDesk MSI offline using msitools."""
import argparse
import base64
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import uuid


INSTALL = r"Software\DirectDesk\InstallState\DirectDesk"


def profile_text(raw):
    profile = json.loads(raw)
    if not isinstance(profile, dict) or set(profile) != {"server", "key"}:
        raise ValueError("Expected a server and public signing key")
    server, key = profile["server"], profile["key"]
    if not isinstance(server, str) or not isinstance(key, str):
        raise ValueError("Expected two strings")
    host, _, port = server.partition(":")
    if not re.fullmatch("[0-9]{1,5}", port) or not 3 <= int(port) <= 65534:
        raise ValueError("Invalid directory port")
    if re.fullmatch(r"[0-9.]+", host):
        addr = ipaddress.IPv4Address(host)
        if addr.is_multicast or addr.is_unspecified or int(addr) == 0xFFFFFFFF:
            raise ValueError("Invalid directory address")
    elif len(host) > 253 or "." not in host or not all(
        re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", label)
        for label in host.split(".")
    ):
        raise ValueError("Invalid directory host")
    pk = base64.b64decode(key, validate=True)
    if len(pk) != 32 or not any(pk) or base64.b64encode(pk).decode() != key:
        raise ValueError("Expected a canonical public key")
    return json.dumps(profile, separators=(",", ":"))


def run(*args):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout


def table(msi, name):
    # Binary columns (e.g. Icon) are exported as separate files by msitools.
    with tempfile.TemporaryDirectory() as work:
        return subprocess.run(["msiinfo", "export", msi.resolve(), name], cwd=work, check=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.decode().splitlines()


def guid():
    return "{" + str(uuid.uuid4()).upper() + "}"


def customize(source, profile, target):
    settings = profile_text(profile.read_bytes())
    if source.resolve() == target.resolve() or source.suffix.lower() != ".msi":
        raise ValueError("Choose separate input and output MSI files")
    if target.suffix.lower() != ".msi" or target.exists():
        raise ValueError("Output must be a new MSI")
    streams = run("msiinfo", "streams", source).splitlines()
    if b"cab1.cab" not in streams or any(b"DigitalSignature" in item for item in streams):
        raise ValueError("Expected an unsigned offline installer")
    registry = table(source, "Registry")
    values = [row.split("\t") for row in registry[3:]]
    install, = [row for row in values if row[1:5] == ["2", INSTALL, "InstallLocation", "[INSTALLDIR]"]]
    if not any(row[2:4] == [INSTALL, "BuildDate"] for row in values) or any(
            row[3] == "IdDirectory" for row in values):
        raise ValueError("Expected an unconfigured installer with machine profile support")
    registry.append("\t".join(["DirectDeskId", "2", INSTALL, "IdDirectory", settings, install[5]]))
    properties = table(source, "Property")
    if "ProductName\tDirectDesk" not in properties or "ALLUSERS\t1" not in properties:
        raise ValueError("Expected the per-machine DirectDesk product")
    product, = [row for row in properties if row.startswith("ProductCode\t")]
    properties[properties.index(product)] = "ProductCode\t" + guid()
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        work = Path(tmp)
        out = work / "configured.msi"
        shutil.copyfile(source, out)
        for name, rows in (("Registry", registry), ("Property", properties)):
            data = work / (name + ".idt")
            data.write_bytes(("\r\n".join(rows) + "\r\n").encode())
            run("msibuild", out, "-i", data)
            if sorted(table(out, name)) != sorted(rows):
                raise ValueError(f"Failed to verify {name} table")
        # Installer caches packages by GUID. Never reuse the original product or package code.
        revision = guid()
        run("msibuild", out, "-s", "DirectDesk", "DirectDesk contributors", "x64;1033", revision)
        summary = run("msiinfo", "suminfo", out)
        if revision.encode() not in summary or b"x64;1033" not in summary:
            raise ValueError("Incorrect MSI summary")
        for name in run("msiinfo", "tables", source).decode().splitlines():
            if name not in ("_SummaryInformation", "Registry", "Property"):
                if sorted(table(source, name)) != sorted(table(out, name)):
                    raise ValueError(f"Changed installer table {name}")
        if sorted(streams) != sorted(run("msiinfo", "streams", out).splitlines()):
            raise ValueError("Embedded stream list changed")
        for name in streams:
            if name != b"\x05SummaryInformation":
                if run("msiinfo", "extract", source, name) != run("msiinfo", "extract", out, name):
                    raise ValueError("Embedded payload changed")
        os.link(out, target)
    print("Verified configured MSI and original cabinet", hashlib.sha256(target.read_bytes()).hexdigest())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("profile", type=Path)
    parser.add_argument("target", type=Path)
    args = parser.parse_args()
    try:
        customize(args.source, args.profile, args.target)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        raise SystemExit(f"MSI configuration failed ({type(exc).__name__}). Check installer and profile.") from None


if __name__ == "__main__":
    main()
