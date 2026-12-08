"""Audit normal and delay-load imports. Run with pefile 2024.8.26."""
import argparse
import hashlib
from pathlib import Path
import pefile


def inspect(path, positive):
    with pefile.PE(str(path)) as pe:
        if pe.FILE_HEADER.Machine != 0x8664:
            raise ValueError("expected an x64 PE")
        directories = (("normal", "DIRECTORY_ENTRY_IMPORT"), ("delay", "DIRECTORY_ENTRY_DELAY_IMPORT"))
        seen = set()
        for label, attr in directories:
            libs = {d.dll.decode("ascii").lower() for d in getattr(pe, attr, [])}
            if label == "normal" and not libs:
                raise ValueError("missing normal import table")
            hits = libs.intersection({"packet.dll", "wpcap.dll"})
            print(path.name, label, "capture imports", sorted(hits))
            seen |= hits
        if seen != ({"packet.dll"} if positive else set()):
            raise ValueError("capture DLL import assertion failed")
        print(path.name, "sha256", hashlib.sha256(path.read_bytes()).hexdigest())


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--expect-packet", "--official-control", dest="expect_packet", action="store_true")
    p.add_argument("binaries", type=Path, nargs="+")
    args = p.parse_args()
    for binary in args.binaries:
        inspect(binary, args.expect_packet)
