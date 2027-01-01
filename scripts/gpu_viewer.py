"""Run the NVIDIA viewer benchmark inside desktop_e2e's private namespaces."""
import contextlib
import os
from pathlib import Path
import socket
import subprocess
import sys

from desktop_e2e import background, wait


def main():
    parent = os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    if (not parent or str(os.stat("/proc/self/ns/net").st_ino) == parent
            or [name for _, name in socket.if_nameindex()] != ["lo"]
            or os.environ.get("XDG_RUNTIME_DIR") != "/tmp/session"):
        raise RuntimeError("run in the isolated desktop fixture")
    sway, size, *test = sys.argv[1:]
    if size not in ("1920x1080", "2560x1440", "3840x2160"):
        raise ValueError("unsupported test screen")
    runtime = Path("/tmp/session")
    config = runtime / "sway.conf"
    config.write_text(f"xwayland disable\noutput * mode --custom {size}@120Hz\n"
                      "default_border none\ndefault_floating_border none\nseat seat0 fallback true\n")
    with contextlib.ExitStack() as stack:
        # The compositor has no physical outputs or access to the login session.
        env = dict(os.environ, WLR_RENDER_DRM_DEVICE="/dev/dri/renderD128",
                   WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="gles2")
        compositor = background(stack, [sway, "--unsupported-gpu", "-c", str(config)], env)

        def socket_name():
            if compositor.poll() is not None:
                raise RuntimeError("headless compositor stopped")
            return next((p.name for p in runtime.glob("wayland-*") if p.is_socket()), None)

        display = wait("private Wayland socket", socket_name, timeout=10)
        xserver = background(stack, ["Xwayland", ":63", "-noreset", "-nolisten", "tcp"],
                             dict(os.environ, WAYLAND_DISPLAY=display))
        viewer = dict(os.environ, DISPLAY=":63", XDG_SESSION_TYPE="x11")

        def ready():
            if xserver.poll() is not None:
                raise RuntimeError("private Xwayland stopped")
            result = subprocess.run(["xrandr", "--current"], env=viewer,
                                    capture_output=True, text=True, timeout=3)
            return result.returncode == 0 and "current " + size.replace("x", " x ") in result.stdout

        wait("GPU viewer resolution", ready, timeout=10)
        # Only the nested fixture needs capabilities for its two NAT gateways.
        # /tmp, /run and /dev are already private in the outer namespace.
        subprocess.run(["bwrap", "--die-with-parent", "--unshare-user", "--uid", "0", "--gid", "0",
                        "--unshare-net", "--unshare-pid", "--cap-add", "CAP_NET_ADMIN",
                        "--cap-add", "CAP_SYS_ADMIN", "--ro-bind", "/", "/", "--bind", "/tmp", "/tmp",
                        "--bind", "/run", "/run", "--dev-bind", "/dev", "/dev", "--proc", "/proc",
                        *test], env=viewer, check=True)


if __name__ == "__main__":
    main()
