"""Build the integrated Flutter bundle after scripts/prepare_backend.py and FRB generation."""
import os
from pathlib import Path
import platform
import subprocess
import sys

from baseline_build import main
from prepare_backend import DESKTOP
from stage_sidecar import stage


def check_linux_codecs():
    # FFmpeg can finish successfully after silently skipping VA-API.
    archive = Path(os.environ["VCPKG_ROOT"]) / "installed/x64-linux/lib/libavcodec.a"
    symbols = subprocess.check_output(["nm", "-g", "--defined-only", archive], text=True).split()
    required = {
        f"ff_{codec}_{backend}"
        for codec in ("h264", "hevc")
        for backend in ("nvenc_encoder", "nvdec_hwaccel", "amf_encoder", "vaapi_encoder", "vaapi_hwaccel")
    }
    missing = required.difference(symbols)
    if missing:
        raise RuntimeError("Incomplete FFmpeg hardware support: " + ", ".join(sorted(missing)))


if __name__ == "__main__":
    # Match RustDesk's desktop targets. The VRAM path uses Windows D3D11.
    features = "flutter,hwcodec"
    if sys.platform == "win32":
        features += ",vram"
    if sys.argv[1:] == ["--print-features"]:
        print(features)
    else:
        if sys.platform == "linux" and platform.machine() == "x86_64":
            check_linux_codecs()
        main(DESKTOP, stage, features)
