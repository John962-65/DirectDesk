"""Full capture -> hardware encode -> UDP tunnel -> native decode measurement."""
import contextlib
import ctypes
import json
import threading
import time


@contextlib.contextmanager
def animation(width, height, *, display=None, hz=90, fine_lines=False):
    # The caller has already isolated both the X server and network.
    x11 = ctypes.CDLL("libX11.so.6")
    display_type = ctypes.c_void_p
    window = ctypes.c_ulong
    gc = ctypes.c_void_p
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = display_type
    x11.XDefaultRootWindow.argtypes = [display_type]
    x11.XDefaultRootWindow.restype = window
    x11.XCreateGC.argtypes = [display_type, window, ctypes.c_ulong, ctypes.c_void_p]
    x11.XCreateGC.restype = gc
    x11.XSetForeground.argtypes = [display_type, gc, ctypes.c_ulong]
    x11.XFillRectangle.argtypes = [display_type, window, gc] + [ctypes.c_int] * 4
    x11.XFlush.argtypes = [display_type]
    x11.XFreeGC.argtypes = [display_type, gc]
    x11.XCloseDisplay.argtypes = [display_type]
    screen = x11.XOpenDisplay(display.encode() if display else None)
    assert screen
    root = x11.XDefaultRootWindow(screen)
    brush = x11.XCreateGC(screen, root, 0, None)
    stop = threading.Event()
    mark = threading.Event()

    def draw():
        # Static opposite corners make an off-by-one update visible after conversion.
        for x, y, color in ((0, 0, 0x00ff00), (width - 64, height - 64, 0xff00ff)):
            x11.XSetForeground(screen, brush, color)
            x11.XFillRectangle(screen, root, brush, x, y, 64, 64)
        # Single-pixel, nearly isoluminant ink on alternating columns.
        # 4:2:0 averages the chroma of each pair into the same color.
        if fine_lines:
            for x in range(width):
                x11.XSetForeground(screen, brush, 0xf02050 if x % 2 else 0x208080)
                x11.XFillRectangle(screen, root, brush, x, 0, 1, height // 2)
        tick = 0
        while not stop.is_set():
            tick += 1
            for band in range(10):
                x11.XSetForeground(screen, brush, (tick * 0x20503 + band * 0x1f3941) & 0xffffff)
                top = height // 2 if fine_lines else 64
                y = top + (height - top - 64) * band // 10
                x11.XFillRectangle(screen, root, brush, (tick * 11) % width, y,
                                   width // 4, (height - top - 64) // 10)
            if mark.is_set():
                x11.XSetForeground(screen, brush, 0x415ae2)
                x11.XFillRectangle(screen, root, brush, 0, 0, width, height // 2)
            x11.XFlush(screen)
            stop.wait(1 / hz)

    worker = threading.Thread(target=draw)
    worker.start()
    try:
        yield mark.set
    finally:
        stop.set()
        worker.join()
        x11.XFreeGC(screen, brush)
        x11.XCloseDisplay(screen)


def measure(host, client, bins, wait, resolution, minimum):
    width, height = map(int, resolution.split("x"))
    endpoint = wait("UDP listener", lambda: host.udp_endpoint(bins))
    client.cli(bins, "connector", "add", endpoint)
    wait("UDP P2P", lambda: host.udp_p2p(bins) and client.udp_p2p(bins))
    wait("peer ready", lambda: any(p["id"] == host.uuid for p in client.peers()))
    host.call("set_controlled", enabled=True)
    client.call("fixture_port", peer=host.uuid)
    assert client.call("fixture_handshake", peer=host.uuid, mode="hold",
                       password=host.call("fixture_password"))
    with animation(width, height):
        result = client.call("fixture_video")
    if "error" in result:
        raise RuntimeError(f"video benchmark failed at {result['error']}")
    result["accelerator"].update(host.call("fixture_encoder"))
    print("BENCH", json.dumps(result, sort_keys=True), flush=True)
    assert host.udp_p2p(bins) and client.udp_p2p(bins)
    assert result["codec"] in ("H264", "H265")
    accel = result["accelerator"]
    assert accel["encoder"].endswith("_nvenc"), "hardware encoder required"
    assert accel["device"] == "AV_HWDEVICE_TYPE_CUDA", "hardware decoder required"
    assert (result["width"], result["height"]) == (width, height)
    assert result["motion_frames"] >= sum(result["fps"]) * 0.90, "repeated stale RGB frames"
    assert min(result["fps"]) >= minimum, "decoded FPS below the requested floor"
    host.call("set_controlled", enabled=False)


def image_reader():
    x11 = ctypes.CDLL("libX11.so.6")
    ptr = ctypes.c_void_p
    win = ctypes.c_ulong
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ptr
    x11.XDefaultRootWindow.argtypes = [ptr]
    x11.XDefaultRootWindow.restype = win
    x11.XGetImage.argtypes = [ptr, win, ctypes.c_int, ctypes.c_int,
                             ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_int]
    x11.XGetImage.restype = ptr
    x11.XGetPixel.argtypes = [ptr, ctypes.c_int, ctypes.c_int]
    x11.XGetPixel.restype = ctypes.c_ulong
    x11.XDestroyImage.argtypes = [ptr]
    x11.XCloseDisplay.argtypes = [ptr]
    return x11


def scanline(x11, display, window, x, y, width):
    image = x11.XGetImage(display, window, x, y, width, 1, -1, 2)
    assert image
    try:
        return tuple(x11.XGetPixel(image, offset, 0)
                     for offset in range(0, width, max(1, width // 75)))
    finally:
        x11.XDestroyImage(image)


@contextlib.contextmanager
def recovery_marker(window):
    """Observe the upper half of the remote canvas in the isolated 1100 × 800 client."""
    x11 = image_reader()
    display = x11.XOpenDisplay(None)
    assert display

    def visible():
        # Require both ends of the stripe. A single moving band or cursor
        # cannot mark recovery. The caller also verifies a full screenshot.
        pixels = scanline(x11, display, int(window), 432, 276, 240)
        for group in (pixels[:20], pixels[-20:]):
            hits = sum(abs((v >> 16 & 255) - 65) + abs((v >> 8 & 255) - 90)
                       + abs((v & 255) - 226) < 53 for v in group)
            if hits < 15:
                return False
        return True

    try:
        yield visible
    finally:
        x11.XCloseDisplay(display)


def scanline_rates(x11, display, window, x, y, width, seconds, interval=0.003):
    """Count changes visible to X11. A sample may miss frames, especially on a busy GPU."""
    previous = None
    started = time.monotonic()
    for second in range(1, seconds + 1):
        count = 0
        while time.monotonic() < started + second:
            pixels = scanline(x11, display, window, x, y, width)
            if previous is not None and previous != pixels:
                count += 1
            previous = pixels
            time.sleep(interval)
        yield count


def window_rates(screen, display, resolution):
    """Measure session throughput and visible changes separately on two private X servers."""
    import os
    import re

    width, height = map(int, resolution.split("x"))
    assert display == ":70" and os.environ["DISPLAY"] != display
    screen.see("FPS")
    rates = []
    updates = []

    # A single scanline through the moving bands avoids transferring the
    # entire native surface on every poll. Only aggregate counts leave here.
    x11 = image_reader()
    window = x11.XOpenDisplay(None)
    assert window
    root = x11.XDefaultRootWindow(window)
    try:
        with animation(width, height, display=display):
            time.sleep(9)
            for count in scanline_rates(x11, window, root, 134, 530, 925, 20):
                # The egui toolbar replaces its accessibility node as the
                # live measurements change. Read this second's label.
                monitor = screen.see("FPS")
                match = re.search(r"\b(\d+)\s+FPS\b", monitor.name or "")
                assert match, "missing FPS row in quality monitor"
                rates.append(int(match[1]))
                updates.append(count)
    finally:
        x11.XCloseDisplay(window)
    print("WINDOW", json.dumps({"resolution": resolution, "monitor_fps": rates,
                                "scanline_changes": updates}), flush=True)
    assert min(rates) > 0 and min(updates) > 0, "desktop stopped updating"
