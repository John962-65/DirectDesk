"""Full capture -> hardware encode -> UDP tunnel -> native decode measurement."""
import contextlib
import ctypes
import json
import threading


@contextlib.contextmanager
def animation(width, height):
    # Always called from backend_e2e inside its private Xvfb and network namespace.
    x11 = ctypes.CDLL("libX11.so.6")
    display = ctypes.c_void_p
    window = ctypes.c_ulong
    gc = ctypes.c_void_p
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = display
    x11.XDefaultRootWindow.argtypes = [display]
    x11.XDefaultRootWindow.restype = window
    x11.XCreateGC.argtypes = [display, window, ctypes.c_ulong, ctypes.c_void_p]
    x11.XCreateGC.restype = gc
    x11.XSetForeground.argtypes = [display, gc, ctypes.c_ulong]
    x11.XFillRectangle.argtypes = [display, window, gc] + [ctypes.c_int] * 4
    x11.XFlush.argtypes = [display]
    x11.XFreeGC.argtypes = [display, gc]
    x11.XCloseDisplay.argtypes = [display]
    screen = x11.XOpenDisplay(None)
    assert screen
    root = x11.XDefaultRootWindow(screen)
    brush = x11.XCreateGC(screen, root, 0, None)
    stop = threading.Event()

    def draw():
        # Static opposite corners make an off-by-one update visible after conversion.
        for x, y, color in ((0, 0, 0x00ff00), (width - 64, height - 64, 0xff00ff)):
            x11.XSetForeground(screen, brush, color)
            x11.XFillRectangle(screen, root, brush, x, y, 64, 64)
        tick = 0
        while not stop.is_set():
            tick += 1
            for band in range(10):
                x11.XSetForeground(screen, brush, (tick * 0x20503 + band * 0x1f3941) & 0xffffff)
                y = 64 + (height - 128) * band // 10
                x11.XFillRectangle(screen, root, brush, (tick * 11) % width, y,
                                   width // 4, (height - 128) // 10)
            x11.XFlush(screen)
            stop.wait(1 / 90)

    worker = threading.Thread(target=draw)
    worker.start()
    try:
        yield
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
