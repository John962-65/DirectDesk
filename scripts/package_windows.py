"""Build one x64 MSI and an offline EXE wrapping the very same MSI with WiX 4."""
import argparse
import hashlib
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from xml.etree import ElementTree as ET

from release_files import DESKTOP, DIST, PACKAGING, check_payload, digest, stage_licenses, version

WIX = "http://wixtoolset.org/schemas/v4/wxs"


def build_date(version_file):
    match = re.search(r'^pub const BUILD_DATE: &str = "([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2})";$',
                      version_file.read_text(encoding="utf-8"), re.MULTILINE)
    if not match:
        raise ValueError("Missing native build date")
    return match.group(1)


def harvest(payload, path, date):
    """Use stable identifiers; one file and one key path per component."""
    source = ET.Element("Wix", xmlns=WIX)
    fragment = ET.SubElement(source, "Fragment")
    group = ET.SubElement(fragment, "ComponentGroup", Id="Payload", Directory="INSTALLDIR")
    for file in sorted(payload.rglob("*")):
        if not file.is_file():
            continue
        relative = file.relative_to(payload)
        key = hashlib.sha256(relative.as_posix().casefold().encode()).hexdigest()[:32]
        component = ET.SubElement(group, "Component", Id="C" + key, Guid="*", Bitness="always64")
        if relative.parent != Path("."):
            component.set("Subdirectory", str(relative.parent))
        row = ET.SubElement(component, "File", Id="F" + key, Source=str(file), KeyPath="yes")
        if relative == Path("DirectDesk.exe"):
            ET.SubElement(row, "Shortcut", Id="StartMenu", Name="DirectDesk", Directory="ProgramMenuFolder",
                          Advertise="yes", WorkingDirectory="INSTALLDIR")
            for name, value in (("InstallLocation", "[INSTALLDIR]"), ("BuildDate", date)):
                ET.SubElement(component, "RegistryValue", Root="HKLM",
                              Key=r"Software\DirectDesk\InstallState\DirectDesk",
                              Name=name, Type="string", Value=value)
            ET.SubElement(component, "ServiceInstall", Name="DirectDesk", DisplayName="DirectDesk",
                          Type="ownProcess", Start="auto", ErrorControl="normal", Arguments="--service")
            ET.SubElement(component, "ServiceControl", Name="DirectDesk", Start="install", Stop="both",
                          Remove="uninstall", Wait="yes", Id="ControlDirectDesk")
    ET.ElementTree(source).write(path, encoding="utf-8", xml_declaration=True)


def verified_embedded_msi(exe, msi):
    # WiX restores payload names from the BA manifest and puts chain packages under -o.
    payloads = exe.parent / "burn-packages"
    subprocess.run(["wix", "burn", "extract", exe, "-o", payloads, "-oba", exe.parent / "burn-ba"],
                   check=True, timeout=180)
    matches = [file for file in payloads.rglob("*.msi") if file.is_file()]
    if len(matches) != 1:
        raise ValueError(f"Expected one embedded MSI in the Burn chain, found {len(matches)}")
    checksum = digest(matches[0])
    if checksum != digest(msi):
        raise ValueError("Offline EXE payload is not the verified MSI")
    print("Embedded MSI matches standalone MSI, SHA-256", checksum, flush=True)
    return matches[0]


def main():
    from pe_imports import inspect

    parser = argparse.ArgumentParser()
    parser.add_argument("tag")
    args = parser.parse_args()
    parts = version(args.tag)
    base = ".".join(parts.groups()[:3])
    # MSI compares three numeric fields. Keep prereleases before the final patch in that ordering.
    stage = parts.group(4)
    serial = int(parts.group(5) or 0)
    if serial > 63:
        raise ValueError("Windows packaging supports prerelease sequence numbers 0 to 63")
    build = int(parts.group(3)) * 256 + {None: 255, "alpha": 0, "beta": 64, "rc": 128}[stage] + serial
    if build > 65535 or max(map(int, parts.groups()[:2])) > 255:
        raise ValueError("Version exceeds Windows Installer numeric fields")
    product = f"{parts.group(1)}.{parts.group(2)}.{build}"
    DIST.mkdir(parents=True, exist_ok=True)
    stem = f"DirectDesk-{args.tag[1:]}-windows-x64"
    with tempfile.TemporaryDirectory(dir=DIST.parent) as temp:
        work = Path(temp)
        msi, exe = (work / (stem + suffix) for suffix in (".msi", ".exe"))
        source = DESKTOP / "flutter/build/windows/x64/runner/Release"
        payload = work / "payload"
        shutil.copytree(source, payload, ignore=shutil.ignore_patterns("*.pdb", "*.ilk", "*.lib", "*.exp"))
        (payload / "rustdesk.exe").rename(payload / "DirectDesk.exe")
        stage_licenses(payload / "licenses")
        # A test build can regenerate version.rs after the release DLL was linked.
        date = build_date(DESKTOP.parent / "windows-version.rs")
        if date.encode() not in (payload / "librustdesk.dll").read_bytes():
            raise ValueError("Build date differs from the packaged desktop library")
        harvest(payload, work / "files.wxs", date)
        defs = ["-arch", "x64", "-d", f"Version={product}", "-d", f"Icon={DESKTOP / 'res/icon.ico'}"]
        subprocess.run(["wix", "build", *defs, "-pdbtype", "none", PACKAGING / "windows/installer.wxs",
                        work / "files.wxs", "-o", msi], cwd=work, check=True)
        subprocess.run(["wix", "build", *defs, "-pdbtype", "none", "-ext", "WixToolset.Bal.wixext",
                        "-d", f"Msi={msi}", PACKAGING / "windows/bootstrapper.wxs", "-o", exe], cwd=work, check=True)
        embedded_msi = verified_embedded_msi(exe, msi)
        admin = work / "admin"
        subprocess.run(["msiexec", "/a", embedded_msi, "/qn", f"TARGETDIR={admin}"], check=True, timeout=180)
        runner, = admin.rglob("DirectDesk.exe")
        restored = runner.parent
        check_payload(restored, "win32-x64")
        for file in payload.rglob("*"):
            if file.is_file() and digest(file) != digest(restored / file.relative_to(payload)):
                raise ValueError(f"MSI payload mismatch: {file.name}")
        for file in restored.rglob("*"):
            if not file.is_file():
                continue
            if file.name.lower() in ("packet.dll", "wpcap.dll"):
                raise ValueError("Unexpected capture library in MSI")
            with file.open("rb") as stream:
                is_pe = stream.read(2) == b"MZ"
            if is_pe or file.suffix.lower() in (".dll", ".exe"):
                inspect(file, False)
        inspect(exe, False)
        subprocess.run([sys.executable, Path(__file__).with_name("transport_probe.py"),
                        restored / "sidecar"], check=True)
        for file in (msi, exe):
            file.replace(DIST / file.name)
        print("Validated both Windows installers", base)


if __name__ == "__main__":
    main()
