"""Desktop input-to-visible measurements on the two isolated X11 displays."""
import ctypes as ct
import json
import math
import os
import statistics
import subprocess
import time

from video_bench import animation, scanline_rates


def report(label, samples):
    samples = sorted(samples)
    print("INTERACTION", label, json.dumps({
        "samples": len(samples),
        "median_ms": round(statistics.median(samples), 1),
        "p95_ms": round(samples[math.ceil(len(samples) * .95) - 1], 1),
    }), flush=True)



def quality_controls(screen, host, remote, resolution, window, check_standby, target_fps, seconds):
    """Use actual pointer clicks and verify the sender, selection and measured FPS."""
    import re
    width, height = map(int, resolution.split("x"))

    def press(name):
        screen.focus_editor(window, name)

    def checked(name):
        item = screen.find(name, exact=True)
        return item and item.getState().contains(screen.at.STATE_CHECKED)

    def wait_selection(name):
        screen.wait("checked " + name, lambda: checked(name), timeout=4)

    def readings():
        row = screen.find("实际解码")
        found = row and re.search(r"实际解码 (\d+) FPS · 提交绘制 (\d+) FPS", row.name or "")
        return tuple(map(int, found.groups())) if found else None

    press("画质")
    screen.see("目标帧率")
    for fps in [15, 30, 60] + ([target_fps] if target_fps > 60 else []):
        label = f"{fps} FPS"
        press(label)
        wait_selection(label)
        screen.wait("sender applied " + label, lambda: host.call("fixture_qos")["fps"] == fps,
                    timeout=12)
    check_standby()
    slow = []
    with animation(width, height, display=remote, hz=target_fps * 1.5):
        for name, key in [("流畅", "Low"), ("均衡", "Balanced"), ("高画质", "Best")]:
            press(name)
            wait_selection(name)
            wait_selection(f"{target_fps} FPS")
            screen.wait("sender applied " + key, lambda: host.call("fixture_qos")["quality"] == key,
                        timeout=5)
            screen.wait("moving desktop", lambda: (readings() or (0, 0))[0] > 5, timeout=10)
            time.sleep(2)
            decoded, painted, costs = [], [], []
            for sample in range(seconds):
                # Keep relay traffic checks in short windows. Each endpoint
                # sends an authenticated keepalive every 12 seconds.
                if sample and sample % 6 == 0:
                    check_standby()
                time.sleep(1)
                decoded_fps, paint_fps = screen.wait("current frame rates", readings, timeout=2)
                decoded.append(decoded_fps)
                painted.append(paint_fps)
                timing = screen.find("等待绘制")
                if timing:
                    match = re.search(r"排队 ([\d.]+)\s+解码 ([\d.]+)\s+等待绘制 ([\d.]+)", timing.name or "")
                    if match:
                        costs.append(tuple(map(float, match.groups())))
            path = next((name.replace(" ", "-") for name in
                         ("GPU NV12", "GPU D3D11", "GPU IOSurface", "NV12")
                         if screen.find(name)), "RGBA")
            print("QUALITY", key, path, "decoder", decoded, "paint", painted,
                  "encoder", host.call("fixture_encoder"), flush=True)
            if os.environ.get("DIRECTDESK_LAB_GPU_VIEWER"):
                assert path == "GPU-NV12", "NVIDIA viewer fell back to a CPU copy"
            if costs:
                print("PLAYBACK", key, "queue_decode_paint_ms",
                      [round(statistics.median(values), 1) for values in zip(*costs)], flush=True)
            check_standby()
            if statistics.median(decoded) <= 30 or statistics.median(painted) <= 30:
                slow.append(key)
        press("画质")
        screen.wait("menu dismissed", lambda: not screen.find("目标帧率"), timeout=3)
        press("画质")
        wait_selection("高画质")
        wait_selection(f"{target_fps} FPS")
        press("均衡")
        wait_selection("均衡")
        press("画质")
        screen.wait("menu dismissed", lambda: not screen.find("目标帧率"), timeout=3)
    return slow


def toggle_fullscreen(screen, window, enabled, width, height):
    def command(*args):
        return subprocess.check_output(args, timeout=5)

    def applied():
        state = command("xprop", "-id", window, "_NET_WM_STATE")
        return (b"_NET_WM_STATE_FULLSCREEN" in state) == enabled

    def matched_size():
        geometry = command("xdotool", "getwindowgeometry", "--shell", window)
        fields = dict(line.split("=", 1) for line in geometry.decode().splitlines())
        return (int(fields["WIDTH"]), int(fields["HEIGHT"])) == (width, height)

    command("xdotool", "key", "--clearmodifiers", "F11")
    screen.wait("window manager fullscreen state", applied, timeout=6)
    if enabled:
        screen.wait("unscaled fullscreen geometry", matched_size, timeout=6)
        command("xdotool", "mousemove", "--window", window, str(width // 2), str(height // 2))
        screen.wait("hidden fullscreen toolbar", lambda: not screen.find("退出全屏"), timeout=5)
        assert not screen.find("首页", exact=True)
    else:
        screen.see("首页", exact=True)
        screen.see("直连", exact=True)


def interaction(screen, host, remote, resolution, window, check_standby, target_fps, *, fullscreen=False, seconds=6):
    """Change a patch only when the *receiver* sees the new input.

    A single monotonic clock covers both ends. The final sample is taken
    from the release client's visible X11 pixels, after decode and paint.
    No screen data, keystrokes or connection details leave the sandbox.
    """
    assert os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    assert str(os.stat("/proc/self/ns/net").st_ino) != os.environ["DIRECTDESK_LAB_PARENT_NET"]
    assert remote == ":70" and os.environ["DISPLAY"] != remote
    width, height = map(int, resolution.split("x"))
    # The default 1100 x 800 window has a tab strip and a toolbar above the canvas.
    center_x, center_y = (width // 2, height // 2) if fullscreen else (550, 430)
    lib = ct.CDLL("libX11.so.6")
    ptr, number, xid = ct.c_void_p, ct.c_int, ct.c_ulong

    def bind(name, result, *args):
        method = getattr(lib, "X" + name)
        method.restype, method.argtypes = result, list(args)
        return method

    connect = bind("OpenDisplay", ptr, ct.c_char_p)
    close = bind("CloseDisplay", number, ptr)
    root = bind("DefaultRootWindow", xid, ptr)
    create = bind("CreateGC", ptr, ptr, xid, xid, ptr)
    release = bind("FreeGC", number, ptr, ptr)
    pen = bind("SetForeground", number, ptr, ptr, xid)
    fill = bind("FillRectangle", number, ptr, xid, ptr, number, number, number, number)
    flush = bind("Flush", number, ptr)
    query = bind("QueryPointer", number, ptr, xid, ptr, ptr, ptr, ptr, ptr, ptr, ptr)
    move = bind("WarpPointer", number, ptr, xid, xid, number, number, number, number, number, number)
    grab = bind("GetImage", ptr, ptr, xid, number, number, number, number, xid, number)
    pixel = bind("GetPixel", xid, ptr, number, number)
    free = bind("DestroyImage", number, ptr)
    button = ct.CDLL("libXtst.so.6").XTestFakeButtonEvent
    button.restype, button.argtypes = number, [ptr, ct.c_uint, number, xid]
    receiver, viewer = connect(remote.encode()), connect(None)
    assert receiver and viewer
    desktop = root(receiver)
    brush = create(receiver, desktop, 0, None)
    pointer = [ct.c_long() for _ in range(7)]

    def state():
        assert query(receiver, desktop, *(ct.byref(field) for field in pointer))
        return pointer[2].value, bool(pointer[6].value & 256)

    def set_pressed(pressed):
        assert button(viewer, 1, int(pressed), 0)
        flush(viewer)

    def wait_for(check, label):
        started = time.monotonic()
        while not check():
            if time.monotonic() - started > 4:
                raise RuntimeError(label)
            time.sleep(.001)
        return time.monotonic()

    def matches(red):
        image = grab(viewer, int(window), center_x, center_y, 1, 1, -1, 2)
        assert image
        color = pixel(image, 0, 0)
        free(image)
        r, g = (color >> 16) & 255, (color >> 8) & 255
        return (r > 150 and g < 100) if red else (g > 150 and r < 100)

    def draw(red):
        pen(receiver, brush, 0xD11B47 if red else 0x27E352)
        fill(receiver, desktop, brush, width // 4, height // 3, width // 2, height // 3)
        flush(receiver)

    def samples(mode):
        draw(False)
        wait_for(lambda: matches(False), "initial color")
        input_ms, visible_ms = [], []
        idle = mode == "after_idle"
        for index in range(10 if idle else 34):
            if idle:
                # Stop changing the screen for two seconds, then measure
                # the first response. Include the first sample in the result.
                check_standby(toolbar=not fullscreen)
                time.sleep(2)
            red = index % 2 == 0
            direction = -1 if state()[0] >= width // 2 else 1
            started = time.monotonic()
            if idle or mode == "click":
                set_pressed(red)
                arrived = wait_for(lambda: state()[1] == red, "button state")
            else:
                move(viewer, 0, int(window), 0, 0, 0, 0, center_x + direction * 140, center_y)
                flush(viewer)
                arrived = wait_for(lambda: direction * (state()[0] - width // 2) > 20, "motion")
                assert state()[1] == (mode == "drag"), "lost mouse button state"
            draw(red)
            shown = wait_for(lambda: matches(red), "painted response")
            if idle or index >= 4:
                input_ms.append((arrived - started) * 1000)
                visible_ms.append((shown - started) * 1000)
            time.sleep(.015 + index % 7 * .004)
        report(mode + "_input", input_ms)
        report(mode + "_visible", visible_ms)

    try:
        screen.see("FPS")
        assert screen.hardware_codec() == "H264"
        slow = quality_controls(screen, host, remote, resolution, window, check_standby, target_fps, seconds)
        if fullscreen:
            toggle_fullscreen(screen, window, True, width, height)
        with animation(width, height, display=remote, hz=target_fps * 1.5):
            time.sleep(3)
            print("INTERACTION capture_fps", host.call("fixture_qos")["fps"], flush=True)
            if fullscreen:
                updates = []
                for rate in scanline_rates(lib, viewer, int(window), 0, center_y + 10, width,
                                           max(8, min(seconds, 20)), interval=0.0015):
                    updates.append(rate)
                    if len(updates) % 6 == 0:
                        check_standby(toolbar=False)
                print("FULLSCREEN", json.dumps({"resolution": resolution, "target": target_fps,
                                                 "scanline_changes": updates}), flush=True)
                assert min(updates) > 0, "fullscreen desktop stopped updating"
        samples("hover")
        check_standby(toolbar=not fullscreen)
        samples("click")
        if seconds > 6:
            samples("after_idle")
        check_standby(toolbar=not fullscreen)
        set_pressed(True)
        wait_for(lambda: state()[1], "begin drag")
        # Keep a moving background above the response patch so prefetch
        # and queueing latency are exercised even between pointer samples.
        with animation(width, height // 3, display=remote, hz=target_fps * 1.5):
            time.sleep(1)
            samples("drag")
        set_pressed(False)
        wait_for(lambda: not state()[1], "end drag")
        if fullscreen:
            toggle_fullscreen(screen, window, False, width, height)
        print("PASS visible hover, click, drag and remote release", flush=True)
        assert not slow, f"decode or paint stalled at 30 FPS or below for {slow}"
        print(f"PASS quality selection and FPS changes through {target_fps} on the live desktop", flush=True)
    finally:
        set_pressed(False)
        release(receiver, brush)
        close(receiver)
        close(viewer)
