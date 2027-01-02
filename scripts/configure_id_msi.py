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
# MSI compound storage encodes the table name "Registry" two letters per code unit.
REGISTRY_STREAM = "\u4840\u421b\u432a\u45f6\u4735"


def validate_endpoint(endpoint, first, last):
    if not isinstance(endpoint, str) or "%" in endpoint:
        raise ValueError("Expected an endpoint")
    match = re.fullmatch(r"(\[[0-9A-Fa-f:.]+\]|[^:]+):([0-9]{1,5})", endpoint)
    if not match or not first <= int(match[2]) <= last:
        raise ValueError("Invalid endpoint or port")
    host = match[1]
    if host.startswith("[") or re.fullmatch(r"[0-9.]+", host):
        addr = ipaddress.IPv6Address(host[1:-1]) if host.startswith("[") else ipaddress.IPv4Address(host)
        if addr.is_multicast or addr.is_unspecified or (addr.version == 4 and int(addr) == 0xFFFFFFFF):
            raise ValueError("Invalid address")
    elif len(host) > 253 or "." not in host or not all(
        re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", label)
        for label in host.split(".")
    ):
        raise ValueError("Invalid hostname")


def profile_text(raw):
    profile = json.loads(raw)
    if not isinstance(profile, dict) or set(profile) - {"server", "key", "relay"}:
        raise ValueError("Expected a server, public signing key and optional relay")
    validate_endpoint(profile.get("server"), 3, 65534)
    relay = profile.get("relay", "")
    if not isinstance(relay, str):
        raise ValueError("Expected a relay list")
    if relay:
        nodes = {}
        for item in re.split("[,，]", relay):
            endpoint = item.strip()
            validate_endpoint(endpoint, 1, 65535)
            nodes.setdefault(endpoint.lower(), endpoint)
            if len(nodes) > 6:
                raise ValueError("At most six distinct relays are supported")
        profile["relay"] = ",".join(nodes.values())
    key = profile.get("key")
    if not isinstance(key, str):
        raise ValueError("Expected a public key")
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


def registry_order(data, count):
    # MSI stores columns consecutively. Registry starts with its string-ID primary
    # key and contains five string references and one 16-bit Root per row.
    if count <= 0 or len(data) not in (count * 12, count * 17):
        raise ValueError("Unexpected Registry stream size")
    width = 2 if len(data) == count * 12 else 3
    keys = [int.from_bytes(data[i:i + width], "little") for i in range(0, count * width, width)]
    if 0 in keys or len(set(keys)) != count:
        raise ValueError("Invalid Registry primary keys")
    return sorted(range(count), key=keys.__getitem__)


def ordered_registry(msi, rows):
    try:
        import olefile
    except ImportError:
        raise SystemExit("Install python3-olefile to verify Windows Installer table order.") from None

    if rows[0].split("\t") != ["Registry", "Root", "Key", "Name", "Value", "Component_"]:
        raise ValueError("Unexpected Registry schema")
    with olefile.OleFileIO(str(msi)) as storage:
        data = storage.openstream(REGISTRY_STREAM).read()
    order = registry_order(data, len(rows) - 3)
    return rows[:3] + [rows[i + 3] for i in order]


def import_table(msi, name, rows):
    data = msi.parent / (name + ".idt")
    data.write_bytes(("\r\n".join(rows) + "\r\n").encode())
    run("msibuild", msi, "-i", data)


def registry_settings(raw):
    # Registry.Value is an MSI formatted string. Preserve IPv6 brackets as
    # JSON escapes so Windows Installer cannot expand them as properties.
    settings = profile_text(raw).translate({ord("["): r"\u005b", ord("]"): r"\u005d"})
    if len(settings.encode()) > 1024:
        raise ValueError("The installed directory profile exceeds 1024 bytes")
    return settings


def customize(source, profile, target):
    settings = registry_settings(profile.read_bytes())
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
        import_table(out, "Registry", registry)
        import_table(out, "Property", properties)
        # libmsi can reuse a low vacant string ID for the appended record.
        # Reimport in physical primary-key order or Windows fails FileCost with 2211.
        actual = table(out, "Registry")
        ordered = ordered_registry(out, actual)
        if ordered != actual:
            import_table(out, "Registry", ordered)
        # Installer caches packages by GUID. Never reuse the original product or package code.
        revision = guid()
        run("msibuild", out, "-s", "DirectDesk", "DirectDesk contributors", "x64;1033", revision)
        summary = run("msiinfo", "suminfo", out)
        if revision.encode() not in summary or b"x64;1033" not in summary:
            raise ValueError("Incorrect MSI summary")
        actual = table(out, "Registry")
        if actual != ordered_registry(out, actual) or sorted(actual) != sorted(registry):
            raise ValueError("Invalid Registry table order or contents")
        if sorted(table(out, "Property")) != sorted(properties):
            raise ValueError("Failed to verify Property table")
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
