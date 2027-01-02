"""Drive the unmodified release executable on X11. The receiver has its own X server."""

import argparse
import base64
import contextlib
import hashlib
import http.server
from itertools import cycle, islice
import json
import os
from pathlib import Path
import re
import resource
import secrets
import select
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlparse

from backend_e2e import (
    MANUAL_ROUTES, Instance, enable_nvidia, relay_link, release_check, reserve_rustdesk_ports, udp_link, wait
)

HERE = Path(__file__).resolve()
CAMPUS_MODES = ("ice-nat-campus", "ice-nat-campus-local")
CARRIER_MODES = ("ice-nat-carrier", "ice-nat-cgnat")
EGRESS_MODES = ("ice-nat-egress", "ice-nat-egress-missing", *CARRIER_MODES)
BLOCK_MODES = (*EGRESS_MODES, "ice-nat-split", "ice-nat-blocks", "ice-nat-backup", "ice-nat-cold")
HOST_LEASES = ("ice-nat-host-lease", "ice-nat-hotspot")
LEASE_MODES = ("ice-nat-lease", "ice-nat-pcp", "ice-nat-pmp-lease", "ice-nat-revoke", "ice-nat-owner", *HOST_LEASES)
BLOCKED_LEASE_MODES = ("ice-nat-random", "ice-nat-lease-off", "ice-nat-occupied", "ice-nat-stale", "ice-nat-denied", "ice-nat-unreachable")
PRESET_MAPPING = {"ice-nat-lease", "ice-nat-pcp", "ice-nat-pmp-lease", "ice-nat-owner",
                  "ice-nat-occupied", "ice-nat-stale", "ice-nat-denied", "ice-nat-unreachable"}
ROUTER_MODES = ("ice-nat-uplink", "ice-nat-pmp")
HANDSHAKE_MODES = {"ice-nat-dtls": "v6", "ice-nat-dtls4": "v4"}
LOSS_MODES = {"ice-nat-loss": (19, "3"), "ice-nat-burst": (31, "3-4")}
LIVE_NAT_MODES = (*LOSS_MODES, "ice-nat-clock", "ice-nat-recovery", "ice-nat-quality", "ice-nat-no-backup", "ice-nat-early-cut")
STRIDE_MODES = ("ice-nat-stride", "ice-nat-wide", "ice-nat-shift", "ice-nat-skip")
ALIAS_MODES = {"ice-nat-alias": "client", "ice-nat-host-alias": "host", "ice-nat-two": "client",
               "ice-nat-two-only": "host"}
TCP_OBSERVED = ("ice-nat-tcp-observed", "ice-nat-tcp-mixed")
TCP_MODES = ("ice-nat-tcp", "ice-nat-tcp-only", "ice-nat-tcp6", *TCP_OBSERVED)
POOL_MODES = ("ice-nat-pool", "ice-nat-rotate")
PROFILE_MODES = (*STRIDE_MODES, *ALIAS_MODES, *TCP_MODES, *POOL_MODES)
MULTI_V6_MODES = ("ice-nat-multi", "ice-nat-v6-backup")
RACING_NAT_MODES = (*LIVE_NAT_MODES, *PROFILE_MODES, *MULTI_V6_MODES, "ice-nat-sync",
                    "ice-nat-dual", "ice-nat-v6", *HANDSHAKE_MODES, *BLOCK_MODES, *CAMPUS_MODES,
                    *ROUTER_MODES, *LEASE_MODES)
NAT_MODES = ("ice-nat", "ice-nat-tun", "ice-nat-tcp-off", "ice-nat-alt", "ice-nat-campus-off", "ice-nat-uplink-off", *BLOCKED_LEASE_MODES, *RACING_NAT_MODES)
CLICK_MODES = ("ice-click", "ice-approval", "ice-click-forced")
SAVED_RELAY_MODES = ("forced", "ice-forced", "ice-click-forced")
ICE_MODES = ("ice", *CLICK_MODES, *NAT_MODES, "ice-blocked", "ice-forced")


def run(args, **kwargs):
    return subprocess.run(
        args,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=15,
        **kwargs,
    ).stdout


def check_activation_bus(client):
    # Both the tray and a second invocation send links to this session bus name.
    def query(method, name):
        return run([
            "dbus-send", "--session", "--print-reply=literal",
            "--dest=org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus." + method, "string:" + name,
        ]).split()

    assert query("GetConnectionUnixProcessID", "org.directdesk.directdesk") == [
        b"uint32", str(client.pid).encode()
    ]
    assert query("NameHasOwner", "org.rustdesk.rustdesk") == [b"boolean", b"false"]


def background(stack, args, env=None):
    child = subprocess.Popen(
        args,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    def terminate():
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
        child.wait()

    stack.callback(terminate)
    return child


def fake_mihomo(stack, config):
    class Controller(http.server.BaseHTTPRequestHandler):
        tun = {"enable": True, "route-exclude-address": ["192.0.2.0/24"]}

        def do_GET(self):
            response = (
                {"tun": self.tun}
                if self.path == "/configs"
                else {
                    "connections": [
                        {"metadata": {"process": "easytier-core"}, "chains": [chain]}
                        for chain in ("DIRECT", "fixture-proxy")
                    ]
                }
            )
            body = json.dumps(response).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_PATCH(self):
            patch = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert self.path == "/configs" and patch["tun"].get("enable", True)
            self.tun.update(patch["tun"])
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    service = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Controller)
    stack.callback(service.server_close)
    thread = threading.Thread(target=service.serve_forever, daemon=True)
    thread.start()
    stack.callback(service.shutdown)
    directory = config / "mihomo"
    directory.mkdir(parents=True)
    (directory / "config.yaml").write_text(
        f"external-controller: 127.0.0.1:{service.server_port}\n"
    )


FRAME_COLORS = ((204, 38, 156), (38, 200, 136))
SAMPLE_SIZE = (80, 60)


def activate_accessibility():
    import ctypes
    import pyatspi

    # winit loads the X11 keyboard extension at runtime. A link or ldd
    # check alone cannot catch a runner image missing the shared library.
    ctypes.CDLL("libxkbcommon-x11.so.0")

    # AccessKit registers a window when an assistive client is listening.
    for name in ("IsEnabled", "ScreenReaderEnabled"):
        run(["gdbus", "call", "--session", "--dest", "org.a11y.Bus",
             "--object-path", "/org/a11y/bus", "--method", "org.freedesktop.DBus.Properties.Set",
             "org.a11y.Status", name, "<true>"])
    pyatspi.Registry.getDesktop(0)


def frame_hits(colors, target):
    r, g, b = target
    # Allow YUV/RGB rounding in the software codec. Keep the original coverage gate.
    return sum(count for count, (x, y, z) in colors if abs(x - r) + abs(y - g) + abs(z - b) <= 72)


def visible_windows(pid):
    # A transient X11 window may disappear between xdotool listing the tree
    # and querying its attributes. Only a BadWindow invalidates that snapshot.
    args = ["xdotool", "search", "--onlyvisible", "--pid", str(pid), "--name", ".+"]
    for _ in range(3):
        result = subprocess.run(args, capture_output=True)
        if result.returncode == 0:
            return result.stdout.decode().splitlines()
        if b"BadWindow" not in result.stderr:
            if result.returncode == 1 and not result.stderr:
                return []
            raise RuntimeError("X11 window search failed")
    raise RuntimeError("X11 window tree changed during three searches")


class Screen:
    def __init__(self, client, *, display=None):
        import pyatspi

        self.display = display or os.environ["DISPLAY"]
        self.at = pyatspi
        self.client = client

    def nodes(self):
        def visit(node):
            yield node
            for child in node:
                if child:
                    yield from visit(child)

        for app in self.at.Registry.getDesktop(0):
            if app and app.get_process_id() == self.client.pid:
                yield from visit(app)

    def find(self, text, exact=False):
        for node in self.nodes():
            name = node.name or ""
            if name == text or (not exact and text in name):
                return node

    def hardware_codec(self):
        # A status line can contain several measurements.
        for node in self.nodes():
            codec = re.search(r"\bH26[45]\b", node.name or "")
            if codec:
                return codec.group()

    def screenshot(self):
        from PIL import ImageGrab

        return ImageGrab.grab(xdisplay=self.display).convert("RGB")

    def sample(self):
        image = self.screenshot()
        colors = image.resize(SAMPLE_SIZE).getcolors(SAMPLE_SIZE[0] * SAMPLE_SIZE[1])
        return image.size, colors

    def timeout_summary(self):
        # Only log recognized UI labels. An arbitrary accessible name can contain an invite or password.
        labels = ("输入访问密码", "在这台设备上记住密码", "密码错误", "正在连接",
                  "连接失败", "首页", "取消", "确定", "继续", "等待画面", "等待对方确认",
                  "远程控制", "我的设备", "连接设置", "输入对方 ID", "设置", "前往配对",
                  "我的私网设备", "安全与访问", "复制本机 ID", "最近连接",
                  "等待私网直连", "测试直连速度", "验证直连画面", "直连延迟较高",
                  "正在尝试 ID 直连", "直连协商未完成", "双方均无公网映射", "已有映射，直连未通",
                  "本机未获得公网映射", "未收到对端公网映射", "直连握手未完成", "直连身份验证未通过",
                  "鼠标跨屏", "开启跨屏", "跨屏已开启", "粘贴文件", "确认发送", "Keyboard Settings",
                  "显示", "远端分辨率", "全屏", "剪贴板", "双向同步文字和图片",
                  "试帧往返", "画面传输较慢", "稍后重试直连", "隧道延迟")
        try:
            tree = []
            for node in islice(self.nodes(), 60):
                name = (node.name or "").casefold()
                label = next((v for v in labels if v.casefold() in name), "")
                tree.append((node.getRoleName(), label))
            print("Client accessibility nodes", tree, flush=True)
        except Exception as error:
            print("Client accessibility unavailable", type(error).__name__, flush=True)
        size, colors = self.sample()
        total = sum(count for count, _ in colors)
        mean = tuple(sum(count * rgb[i] for count, rgb in colors) // total for i in range(3))
        return {"size": size, "sample": SAMPLE_SIZE, "mean_rgb": mean,
                "target_hits": [frame_hits(colors, color) for color in FRAME_COLORS],
                "common_rgb": sorted(colors, reverse=True)[:4]}

    def wait(self, label, predicate, timeout=45, interval=0.2):
        def check():
            code = self.client.poll()
            if code is not None:
                raise RuntimeError(f"release runner exited with status {code} while waiting for {label}")
            return predicate()

        return wait(label, check, timeout, on_timeout=self.timeout_summary, interval=interval)

    def see(self, text, exact=False):
        return self.wait(
            "visible control: " + text, lambda: self.find(text, exact), timeout=30
        )

    def editor_text(self, label):
        # An empty AccessKit editor can advertise its placeholder before
        # the text interface appears. Retry against a fresh node.
        for node in self.nodes():
            if node.name == label:
                try:
                    return node.queryText().getText(0, -1)
                except NotImplementedError:
                    continue

    def focus_editor(self, win, text):
        node = self.see(text, exact=True)
        x, y, w, h = node.queryComponent().getExtents(self.at.WINDOW_COORDS)
        assert w > 0 and h > 0
        run(["xdotool", "windowactivate", "--sync", win, "mousemove", "--window", win,
             str(x + w // 2), str(y + h // 2), "click", "1", "sleep", "0.2"])

    def click(self, text, exact=False):
        node = self.see(text, exact)
        actions = node.queryAction()
        for i in range(actions.nActions):
            if actions.getName(i).lower() in ("tap", "click", "activate"):
                if actions.doAction(i):
                    time.sleep(0.3)
                    return
        raise RuntimeError(
            "control lacks tap action: "
            + text
            + " "
            + str([actions.getName(i) for i in range(actions.nActions)])
        )


DRAG_SOURCE = """
import gi
import sys
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk, GLib

window = Gtk.Window(title="DirectDeskDragSource")
window.set_decorated(False)
window.set_default_size(72, 72)
window.move(32, 240)
item = Gtk.EventBox()
item.add(Gtk.Label(label="file"))
item.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY)
item.drag_source_add_uri_targets()

def watch_action(item, context):
    def update():
        accepted = context.get_selected_action() & Gdk.DragAction.COPY
        title = "DirectDeskDragReady" if accepted else "DirectDeskDragSource"
        if window.get_title() != title:
            window.set_title(title)
        return True
    GLib.timeout_add(20, update)

item.connect("drag-begin", watch_action)
item.connect("drag-data-get", lambda obj, ctx, data, info, t: data.set_uris(sys.argv[1:]))
window.add(item)
window.show_all()
Gtk.main()
"""


def wait_drag_ready(screen):
    # Window visibility precedes the asynchronous XdndStatus reply to the source.
    def accepted():
        return subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", "^DirectDeskDragReady$"],
            capture_output=True, timeout=2).returncode == 0
    try:
        screen.wait("XDND copy accepted before mouse-up", accepted, timeout=5)
    except RuntimeError:
        for win in run(["xdotool", "search", "--onlyvisible", "--name", "^DirectDesk Drop$"]).splitlines():
            print("XDND target", run(["xdotool", "getwindowgeometry", "--shell", win.decode()]),
                  run(["xprop", "-id", win.decode(), "XdndAware"]),
                  run(["xdotool", "getmouselocation", "--shell"]), flush=True)
        raise


def check_keyboard(screen, win, remote_display, cut=None, after_tab=None):
    """Edit a real GTK field on the isolated receiver through the native canvas."""
    receiver = """
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk

window = Gtk.Window(title="DirectDeskKeyboard")
entry = Gtk.Entry()
window.add(entry)
window.show_all()
entry.grab_focus()

def key(widget, event):
    if event.keyval == Gdk.KEY_Tab:
        print("tab", flush=True)
        return True
    if event.keyval == Gdk.KEY_Escape:
        print("escape", flush=True)
        return True
    return False

def submit(widget):
    print("edited" if widget.get_text() == "ab3" else "unexpected", flush=True)

entry.connect("key-press-event", key)
entry.connect("activate", submit)
Gtk.main()
"""
    env = dict(os.environ, DISPLAY=remote_display)
    with contextlib.ExitStack() as scope:
        app = subprocess.Popen(["/usr/bin/python3", "-c", receiver], env=env, stdout=subprocess.PIPE)
        scope.callback(app.wait, 5)
        scope.callback(app.terminate)
        window = run(["xdotool", "search", "--onlyvisible", "--sync", "--name",
                      "^DirectDeskKeyboard$"], env=env).splitlines()[0]
        run(["xdotool", "windowfocus", "--sync", window.decode()], env=env)
        run(["xdotool", "windowactivate", "--sync", win, "mousemove", "--window", win, "524", "415",
             "click", "1", "sleep", "0.3"])
        if cut:
            cut()
            # Measure the first input at the cut. The paced edit below takes
            # hundreds of milliseconds even with a perfect connection.
            run(["xdotool", "key", "--clearmodifiers", "--delay", "5", "Tab"])
            screen.wait("first replayed key", lambda: select.select([app.stdout], [], [], 0)[0],
                        timeout=8, interval=0.005)
            assert app.stdout.readline().strip() == b"tab"
            after_tab()
        run(["xdotool", "type", "--delay", "90", "ab23"])
        for name, expected in [("Tab", b"tab"), ("Escape", b"escape"), ("Left BackSpace Return", b"edited")]:
            run(["xdotool", "key", "--clearmodifiers", "--delay", "90", *name.split()])
            screen.wait("remote keyboard " + name,
                        lambda: select.select([app.stdout], [], [], 0)[0], timeout=8)
            assert app.stdout.readline().strip() == expected
    print("PASS remote keyboard text, tab, escape, navigation and editing", flush=True)


def check_controller(screen, win, remote_display):
    """Check held keys on the receiver X server, including lease renewal."""
    import ctypes as ct

    assert remote_display == ":70" and Path.home() == Path("/tmp/session")
    state = Path.home() / "pad-state"
    lib = ct.CDLL("libX11.so.6")
    lib.XOpenDisplay.restype = ct.c_void_p
    display = ct.c_void_p(lib.XOpenDisplay(remote_display.encode()))
    assert display.value

    def held(symbol):
        code = lib.XKeysymToKeycode(display, ct.c_ulong(ord(symbol)))
        assert 8 <= code <= 255
        bitmap = (ct.c_ubyte * 32)()
        lib.XQueryKeymap(display, bitmap)
        return bool(bitmap[code // 8] & (1 << (code % 8)))

    def expect(label, symbol, pressed):
        screen.wait(label, lambda: held(symbol) == pressed, timeout=5, interval=0.02)

    def mode(name):
        screen.focus_editor(win, "手柄")
        screen.focus_editor(win, name)
        if screen.find("映射为键盘"):
            screen.focus_editor(win, "手柄")
        screen.wait("closed gamepad menu", lambda: not screen.find("映射为键盘"), timeout=5)

    try:
        state.write_text("0")
        mode("映射为键盘")
        for action, symbol in (("a", " "), ("j", "j"), ("d", "d"), ("e", "e")):
            assert not held(symbol)
            state.write_text(action)
            expect("mapped button down " + action, symbol, True)
            # A stick position must survive more than one 700 ms lease.
            time.sleep(1.1 if action == "d" else 0.2)
            assert held(symbol), "mapped key did not stay down"
            state.write_text("0")
            expect("mapped button up " + action, symbol, False)
        state.write_text("j")
        expect("held J", "j", True)
        run(["xdotool", "windowminimize", "--sync", win])
        expect("window focus loss", "j", False)
        state.write_text("0")
        run(["xdotool", "windowmap", "--sync", win, "windowactivate", "--sync", win])
        state.write_text("d")
        expect("stick D", "d", True)
        state.write_text("x")
        expect("unplugged stick", "d", False)
        state.write_text("a")
        expect("reconnected A", " ", True)
        mode("关闭")
        expect("disabled gamepad", " ", False)
    finally:
        state.unlink(missing_ok=True)
        lib.XCloseDisplay(display)
    print("PASS gamepad mapped holds, focus loss, hotplug and disable on the receiver", flush=True)


def receiver_dimensions(remote_display):
    text = run(["xrandr", "--query"], env=dict(os.environ, DISPLAY=remote_display))
    match = re.search(rb"current (\d+) x (\d+)", text)
    return tuple(map(int, match.groups()))


def select_smaller_display(screen, win, remote_display):
    screen.focus_editor(win, "显示")
    screen.see("远端分辨率")
    screen.focus_editor(win, "512 × 384")
    screen.wait("receiver actually changes mode",
                lambda: receiver_dimensions(remote_display) == (512, 384), timeout=12)
    screen.wait("display change acknowledged", lambda: not screen.find("正在切换到"), timeout=12)


def check_full_color(screen, win, remote_display):
    """Verify negotiation and received pixels, without relying on a checkbox."""
    from video_bench import animation
    from PIL import ImageChops

    def edges():
        red = screen.screenshot().getchannel("R")
        # One-pixel red contrast across a run of repeated vertical lines.
        diff = ImageChops.difference(red, ImageChops.offset(red, 1, 0))
        return sum(diff.histogram()[125:])

    with animation(640, 480, display=remote_display, hz=30, fine_lines=True):
        time.sleep(0.6)
        before = edges()
        screen.focus_editor(win, "画质")
        screen.click("真彩 4:4:4", exact=True)
        screen.see("已协商 4:4:4")
        screen.focus_editor(win, "画质")
        screen.wait("one-pixel chroma detail", lambda: edges() > before + 40000, timeout=10)
        after = edges()
        screen.focus_editor(win, "画质")
        screen.click("真彩 4:4:4", exact=True)
        screen.focus_editor(win, "画质")
        screen.wait("return to prior codec", lambda: edges() < before + 20000, timeout=10)
    print(f"PASS 4:4:4 negotiated, single-pixel edges {before} -> {after}, codec restored", flush=True)


def check_display_menu(screen, win, remote_display):
    """Change only the receiver Xvfb, then check real input and the window manager."""
    remote = dict(os.environ, DISPLAY=remote_display)

    def fullscreen():
        return b"_NET_WM_STATE_FULLSCREEN" in run(["xprop", "-id", win, "_NET_WM_STATE"])

    def press(label):
        screen.focus_editor(win, label)

    assert receiver_dimensions(remote_display) == (640, 480)
    select_smaller_display(screen, win, remote_display)
    screen.click("640 × 480   初始", exact=True)
    screen.wait("original receiver mode", lambda: receiver_dimensions(remote_display) == (640, 480), timeout=12)
    screen.wait("receiver original acknowledged", lambda: not screen.find("正在切换到"), timeout=12)
    press("原始大小")
    screen.wait("zoom selected", lambda: not screen.find("远端分辨率"), timeout=4)
    assert receiver_dimensions(remote_display) == (640, 480)

    # Mode acknowledgement can precede presentation of the resized frame.
    # Moving repeatedly to one coordinate need not generate any new X events.
    # Check two distinct positions after the menu closes, with real motion
    # on each retry and the same two-pixel tolerance at both ends.
    for local_x, expected_x in ((390, 160), (710, 480)):
        def move_exactly():
            run(["xdotool", "mousemove", "--window", win, str(local_x - 16), "410",
                 "sleep", "0.04", "mousemove", "--window", win, str(local_x), "410",
                 "sleep", "0.10"])
            pos = run(["xdotool", "getmouselocation", "--shell"], env=remote)
            return abs(int(re.search(rb"^X=(\d+)$", pos, re.M)[1]) - expected_x) <= 2

        screen.wait(f"1:1 zoom pointer at {expected_x}", move_exactly, timeout=8)
    check_full_color(screen, win, remote_display)
    press("显示")
    press("适应窗口")
    run(["xdotool", "key", "--clearmodifiers", "F11"])
    screen.wait("fullscreen window", fullscreen, timeout=6)
    run(["xdotool", "mousemove", "610", "410"])
    screen.wait("fullscreen toolbar hides", lambda: not screen.find("退出全屏"), timeout=5)
    assert not screen.find("首页", exact=True)
    run(["xdotool", "mousemove", "600", "1"])
    screen.see("退出全屏")
    press("退出全屏")
    screen.wait("exit fullscreen", lambda: not fullscreen(), timeout=6)
    screen.see("首页", exact=True)
    press("全屏")
    screen.wait("fullscreen button", fullscreen, timeout=6)
    run(["xdotool", "key", "--clearmodifiers", "F11"])
    screen.wait("F11 exit", lambda: not fullscreen(), timeout=6)
    screen.see("首页", exact=True)
    print("PASS real resolution roundtrip, 1:1 input, fullscreen, auto hide and F11", flush=True)


def check_shared_clipboard(screen, win, remote_display, root):
    """Use two independent X servers. Compare fresh data, never print clipboard values."""
    import io
    from PIL import Image

    remote = dict(os.environ, DISPLAY=remote_display)
    local = os.environ

    def selection(env, mime):
        data = subprocess.run(["xclip", "-selection", "clipboard", "-t", mime, "-o"],
                              env=env, capture_output=True, timeout=4).stdout
        if mime == "image/png":
            if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                return None
            return Image.open(io.BytesIO(data)).convert("RGBA").tobytes()
        return data

    def copy(env, image=False, prefix="双向同步\n"):
        if image:
            mime = "image/png"
            pixels = secrets.token_bytes(160 * 94 * 4)
            stream = io.BytesIO()
            Image.frombytes("RGBA", (160, 94), pixels).save(stream, "PNG")
            data = stream.getvalue()
            expected = pixels
        else:
            mime = "UTF8_STRING"
            data = expected = (prefix + secrets.token_hex(20)).encode()
        fixture = root / ("clip-" + secrets.token_hex(4))
        fixture.write_bytes(data)
        background(scope, ["xclip", "-quiet", "-selection", "clipboard", "-target", mime, str(fixture)], env)
        screen.wait("X11 clipboard ownership", lambda: selection(env, mime) == expected, timeout=5)
        return mime, expected

    def expect_copy(source, target, image=False):
        mime, expected = copy(source, image)
        screen.wait("new " + mime + (" on host" if target is remote else " on viewer"),
                    lambda: selection(target, mime) == expected, timeout=8)

    with contextlib.ExitStack() as scope:
        expect_copy(local, remote)
        expect_copy(remote, local)
        expect_copy(remote, local, True)
        expect_copy(local, remote, True)
        print("PASS real clipboard text and screenshot pixels in both directions", flush=True)
        screen.focus_editor(win, "剪贴板")
        screen.focus_editor(win, "双向同步文字和图片")
        mime, skipped = copy(local)
        time.sleep(0.7)
        assert selection(remote, mime) != skipped, "disabled viewer copied"
        _, other = copy(remote)
        time.sleep(0.7)
        assert selection(local, mime) == skipped, "disabled host copied"
        screen.focus_editor(win, "双向同步文字和图片")
        time.sleep(0.5)
        assert selection(remote, mime) == other, "silent disclosure after enabling"
        screen.focus_editor(win, "发送本机文字或图片")
        screen.wait("explicit clipboard send", lambda: selection(remote, mime) == skipped, timeout=6)
        screen.focus_editor(win, "剪贴板")
        copy(local, prefix="directlink://join?")
        time.sleep(0.7)
        assert selection(remote, mime) == skipped, "invite leaked"
        screen.click("首页", exact=True)
        _, hidden = copy(local)
        time.sleep(0.7)
        assert selection(remote, mime) == skipped, "background viewer copied"
        copy(remote)
        time.sleep(0.7)
        assert selection(local, mime) == hidden, "background host copied"
        screen.click("123456789", exact=True)
        screen.see("剪贴板", exact=True)
        expect_copy(local, remote)
        expect_copy(local, remote, True)
        print("PASS disabled sharing, explicit send, protected invite and background isolation", flush=True)


def check_file_clipboard(screen, win, remote_display, root):
    """Two X11 clipboards, real native key events, bidirectional bytes and revocation."""
    from urllib.parse import unquote, urlsplit

    receiver = """
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk
import sys
window = Gtk.Window(title="DirectDeskPaste")
window.set_default_size(608, 440)
# File managers advertise a URI list alongside a text representation.
# A late text notification must not replace the received file selection.
clip_atom = Gdk.SELECTION_CLIPBOARD
Gtk.selection_add_target(window, clip_atom, Gdk.Atom.intern("text/uri-list", False), 0)
Gtk.selection_add_target(window, clip_atom, Gdk.Atom.intern("UTF8_STRING", False), 1)
def provide(widget, data, target, timestamp):
    if target == 0:
        data.set_uris([sys.argv[1]])
    else:
        data.set_text("file selection text fallback", -1)
window.connect("selection-get", provide)
def on_key(widget, event):
    if event.keyval in (Gdk.KEY_Control_L, Gdk.KEY_Control_R):
        return False
    if event.keyval == Gdk.KEY_F6:
        Gtk.selection_owner_set(window, clip_atom, Gdk.CURRENT_TIME)
        print("local", flush=True)
        return True
    if event.state & Gdk.ModifierType.CONTROL_MASK:
        if event.keyval in (Gdk.KEY_v, Gdk.KEY_c):
            if event.keyval == Gdk.KEY_c:
                Gtk.selection_owner_set(window, clip_atom, Gdk.CURRENT_TIME)
            if event.keyval == Gdk.KEY_v and Gtk.Clipboard.get(clip_atom).wait_is_image_available():
                print("image", flush=True)
            else:
                print("paste" if event.keyval == Gdk.KEY_v else "copy", flush=True)
            return True
    print("other", flush=True)
    return False
window.connect("key-press-event", on_key)
window.show_all()
Gtk.main()
"""
    remote = dict(os.environ, DISPLAY=remote_display)
    clip = ["xclip", "-selection", "clipboard", "-t", "text/uri-list"]

    def selection(env):
        result = subprocess.run([*clip, "-o"], env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=3)
        if result.returncode:
            return []
        return [Path(unquote(urlsplit(row).path)) for row in result.stdout.decode().splitlines()
                if row.startswith("file:")]

    def use_files(scope, env, items):
        owner = subprocess.Popen([*clip, "-i", "-quiet"], env=env, stdin=subprocess.PIPE,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        scope.callback(owner.wait, 4)
        scope.callback(owner.terminate)
        for item in items:
            owner.stdin.write((item.as_uri() + "\r\n").encode())
        owner.stdin.close()
        screen.wait("native selection", lambda: selection(env) == items, timeout=5)

    def verify(env, originals):
        paths = selection(env)
        if [p.name for p in paths] != [p.name for p in originals]:
            return None
        for saved, original in zip(paths, originals):
            assert saved != original and saved.read_bytes() == original.read_bytes()
        return paths

    def focus():
        run(["xdotool", "windowactivate", "--sync", win, "mousemove", "--window", win,
             "524", "415", "click", "1", "sleep", "0.2"])

    with contextlib.ExitStack() as scope:
        def expect_key(name):
            screen.wait("remote " + name, lambda: select.select([app.stdout], [], [], 0)[0], timeout=12)
            assert app.stdout.readline().strip() == name.encode(), "unexpected remote keystroke"

        reverse = root / "反向传输.bin"
        reverse.write_bytes(secrets.token_bytes(98431))
        app = subprocess.Popen(["/usr/bin/python3", "-c", receiver, reverse.as_uri()],
                               env=remote, stdout=subprocess.PIPE)
        scope.callback(app.wait, 5)
        scope.callback(app.terminate)
        window = run(["xdotool", "search", "--onlyvisible", "--sync", "--name",
                      "^DirectDeskPaste$"], env=remote).splitlines()[0]
        run(["xdotool", "windowfocus", "--sync", window.decode()], env=remote)
        focus()
        run(["xdotool", "key", "--clearmodifiers", "--delay", "80", "ctrl+v"])
        expect_key("image")
        print("PASS screenshot paste with the physical Ctrl+V shortcut", flush=True)
        before, empty = root / "文件 #20%.bin", root / "empty.bin"
        before.write_bytes(secrets.token_bytes(180037))
        empty.touch()
        use_files(scope, os.environ, [before, empty])
        screen.focus_editor(win, "剪贴板")
        screen.focus_editor(win, "双向文件剪贴板")
        screen.wait("file clipboard consent", lambda: screen.find("文件剪贴板已连接"), timeout=10)
        assert not selection(remote), "pre-existing selection disclosed"
        focus()
        run(["xdotool", "key", "--clearmodifiers", "--delay", "80", "ctrl+v"])
        expect_key("paste")
        received = verify(remote, [before, empty])
        assert received, "paste fired before file publication"
        print("PASS viewer to host paste, Unicode list and empty file", flush=True)

        # An independent host-side copy must not disclose its paths to
        # the viewer through the ordinary text synchronization service.
        run(["xdotool", "key", "--clearmodifiers", "F6"], env=remote)
        expect_key("local")
        time.sleep(1)
        assert selection(os.environ) == [before, empty], "unsolicited file path text"
        run(["xdotool", "key", "--clearmodifiers", "--delay", "80", "ctrl+c"])
        expect_key("copy")
        assert selection(remote) == [reverse]
        assert run(["xclip", "-selection", "clipboard", "-t", "UTF8_STRING", "-o"],
                   env=remote) == b"file selection text fallback"
        returned = screen.wait("host to viewer copy", lambda: verify(os.environ, [reverse]), timeout=12)
        screen.see("已复制到本机，可粘贴")
        time.sleep(1)
        assert verify(os.environ, [reverse]), "text sync replaced the received file list"
        screen.focus_editor(win, "剪贴板")
        screen.focus_editor(win, "双向同步文字和图片")
        screen.wait("temporary files cleared after revocation",
                    lambda: not any(p.exists() for p in received + returned), timeout=6)
        assert selection(remote) == [reverse], "overwrote a newer selection"
        assert not selection(os.environ)
        if not screen.find("双向同步文字和图片"):
            screen.focus_editor(win, "剪贴板")
        screen.focus_editor(win, "双向同步文字和图片")
        focus()
        assert not screen.find("文件剪贴板已连接"), "silently reopened file clipboard"
    print("PASS host to viewer copy, revoke, cleanup, no silent re-enable", flush=True)


def check_view_drops(screen, win, root, host, enable_sharing):
    """Run a GTK file drag from outside the app into the authenticated desktop."""
    for index, length in enumerate((25073, 65539, 42613)):
        source = root / f"拖放 {index}.bin"
        source.write_bytes(secrets.token_bytes(length))
        sources = [source]
        if index == 1:
            second = root / "second #100%.txt"
            second.write_bytes(secrets.token_bytes(4097))
            sources.append(second)
        destinations = [Path.home() / item.name for item in sources]
        assert not any(item.exists() for item in destinations)
        send = "发送拖入的文件"
        # Exercise both the desktop and the already authenticated file tab.
        if index != 2:
            screen.click("123456789", exact=True)
        run(["xdotool", "windowactivate", "--sync", win])
        if index == 2:
            run(["xdotool", "windowminimize", "--sync", win])
        time.sleep(0.35)
        uris = [item.as_uri() for item in sources]
        with subprocess.Popen(["/usr/bin/python3", "-c", DRAG_SOURCE, *uris]) as drag:
            try:
                window = run(["xdotool", "search", "--sync", "--onlyvisible", "--name",
                              "^DirectDeskDragSource$"]).decode().strip()
                run(["xdotool", "mousemove", "--window", window, "33", "35", "sleep", "0.2", "mousedown", "1"])
                try:
                    for x, y in [(110, 280), (180, 310), (300, 331), (585, 450), (610, 450)]:
                        time.sleep(0.18)
                        run(["xdotool", "mousemove", str(x), str(y)])
                    if index == 2:
                        run(["xdotool", "mousemove", "1199", "450"])
                        def target_visible():
                            return subprocess.run(
                                ["xdotool", "search", "--onlyvisible", "--name", "^DirectDesk Drop$"],
                                capture_output=True, timeout=2).returncode == 0
                        screen.wait("edge drop while minimized", target_visible, timeout=5)
                        print("PASS native drop zone over edge while minimized", flush=True)
                        # No further physical motion. XDND must discover the new
                        # target before release, without shifting the cursor.
                        pos = run(["xdotool", "getmouselocation", "--shell"])
                        assert b"X=1199\nY=450\n" in pos
                    wait_drag_ready(screen)
                finally:
                    run(["xdotool", "mouseup", "1"])
                screen.click(send)
                screen.see("发送至")
                screen.see("确认发送")
                assert not any(item.exists() for item in destinations)
                if index == 0:
                    # Restart sharing in the SAME desktop while its confirmation
                    # is open. A stale confirmation must not authorize an upload.
                    host.call("fixture_mouse", enabled=False)
                    time.sleep(1)
                    host.call("fixture_mouse", enabled=True)
                    run(["xdotool", "windowactivate", "--sync", win])
                    screen.click("123456789", exact=True)
                    enable_sharing()
                    screen.click("123456789 · 传输文件", exact=True)
                    screen.click("确认发送")
                    rejected = destinations[0]
                    continue
                screen.click("确认发送")
                screen.wait("remote view drop", lambda: all(
                    dest.is_file() and dest.read_bytes() == item.read_bytes()
                    for item, dest in zip(sources, destinations)), timeout=12)
                screen.wait("drop consumed once", lambda: not screen.find(send), timeout=3)
                assert source.is_file() and source.stat().st_size == length
                if index == 2:
                    assert not target_visible()
                    print("PASS minimized edge drop, copy and automatic dismissal", flush=True)
            finally:
                drag.terminate()
    assert not rejected.exists()
    print("PASS prior confirmation invalidated on revoke and re-enable, fresh drops match", flush=True)


def check_cross_screen(screen, win, remote_display, root, host, *, direct, password_login):
    def pointer(remote=False):
        env = dict(os.environ, DISPLAY=remote_display) if remote else os.environ
        pos = run(["xdotool", "getmouselocation", "--shell"], env=env)
        return tuple(int(re.search(key + rb"=(\d+)", pos)[1]) for key in (b"X", b"Y"))

    def move(x, y):
        run(["xdotool", "mousemove", str(x), str(y)])

    def remote_button():
        # Read only the primary button state on the isolated receiver.
        import ctypes as c
        x11 = c.CDLL("libX11.so.6")
        x11.XOpenDisplay.restype = c.c_void_p
        display = c.c_void_p(x11.XOpenDisplay(remote_display.encode()))
        assert display.value
        try:
            x11.XDefaultRootWindow.restype = c.c_ulong
            window = c.c_ulong(x11.XDefaultRootWindow(display))
            root_id, child = c.c_ulong(), c.c_ulong()
            coords = [c.c_int() for _ in range(4)]
            mask = c.c_uint()
            assert x11.XQueryPointer(display, window, c.byref(root_id), c.byref(child),
                                     *(c.byref(n) for n in coords), c.byref(mask))
            return bool(mask.value & (1 << 8))
        finally:
            x11.XCloseDisplay(display)

    def enable_sharing():
        run(["xdotool", "mousemove", "--window", win, "550", "58"])
        time.sleep(0.35)
        if not screen.find("鼠标跨屏"):
            # Expand the toolbar if it collapsed during a relay trial or revoke.
            run(["xdotool", "mousemove", "619", "88", "click", "1"])
        screen.click("鼠标跨屏")
        screen.click("开启跨屏")

    # Approach from outside the DirectDesk window, on the physical X screen.
    enable_sharing()
    move(1150, 450)
    time.sleep(0.4)
    move(1199, 450)
    screen.wait("capture on right edge", lambda: pointer() == (600, 450), timeout=5)
    screen.wait("physical remote left edge", lambda: pointer(True)[0] < 30, timeout=5)
    run(["xdotool", "mousemove_relative", "--", "180", "40"])
    screen.wait("remote motion", lambda: 175 < pointer(True)[0] < 220, timeout=5)
    if direct:
        # Keep the pointer on the direct peer until its transport disappears.
        return pointer
    run(["xdotool", "mousedown", "1"])
    try:
        screen.wait("remote button pressed", remote_button, timeout=5)
        run(["xdotool", "mousemove_relative", "--", "-240", "0"])
        screen.wait("drag remains on remote", lambda: pointer(True)[0] < 4, timeout=5)
        assert pointer() == (600, 450)
    finally:
        run(["xdotool", "mouseup", "1"])
    screen.wait("remote button released", lambda: not remote_button(), timeout=5)
    run(["xdotool", "mousemove_relative", "--", "-30", "0"])
    screen.wait("return through seam", lambda: pointer()[0] > 1170, timeout=5)
    print("PASS physical X11 edge, remote motion, drag and reverse crossing", flush=True)
    move(1150, 450)
    time.sleep(0.2)
    move(1199, 450)
    screen.wait("second capture", lambda: pointer() == (600, 450), timeout=5)
    run(["xdotool", "keydown", "Escape", "sleep", "0.12", "keyup", "Escape"])
    screen.wait("emergency return", lambda: pointer()[0] > 1170, timeout=5)
    print("PASS repeat crossing and Escape", flush=True)
    move(1150, 450)
    time.sleep(0.2)
    move(1199, 450)
    screen.wait("capture before revoke", lambda: pointer() == (600, 450), timeout=5)
    run(["xdotool", "mousedown", "1"])
    try:
        screen.wait("button pressed before revoke", remote_button, timeout=4)
        host.call("fixture_mouse", enabled=False)
        screen.wait("local pointer released on revoke", lambda: pointer()[0] > 1170, timeout=5)
        print("PASS revoke released physical capture", flush=True)
        screen.wait("remote button released on revoke", lambda: not remote_button(), timeout=3)
        print("PASS revoke released held button", flush=True)
    finally:
        run(["xdotool", "mouseup", "1"])
    host.call("fixture_mouse", enabled=True)
    move(1150, 450)
    time.sleep(0.5)
    move(1199, 450)
    time.sleep(0.6)
    assert pointer() == (1199, 450), "permission restoration resumed sharing without consent"
    print("PASS granting access again requires new opt-in", flush=True)
    enable_sharing()
    move(1150, 450)
    time.sleep(0.2)
    run(["xdotool", "keydown", "Shift_L", "mousemove", "1199", "450", "sleep", "0.45", "keyup", "Shift_L"])
    screen.wait("authorized file session or its challenge", lambda: screen.find("输入访问密码") or screen.find("粘贴文件"))
    if screen.find("输入访问密码"):
        password_login()
    screen.see("粘贴文件")
    screen.see("/tmp/session")
    assert not screen.find("No active console user logged on")
    source = root / "edge test.bin"
    source.write_bytes(secrets.token_bytes(131079))
    destination = Path.home() / source.name
    assert not destination.exists()
    # Clipboard managers can request TARGETS several times before the paste.
    with subprocess.Popen(["xclip", "-selection", "clipboard", "-t", "text/uri-list", "-i", "-quiet"],
                          stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as clip:
        try:
            clip.stdin.write((source.as_uri() + "\r\n").encode())
            clip.stdin.close()

            def copied():
                # xclip can still be negotiating clipboard ownership.
                result = subprocess.run(
                    ["xclip", "-selection", "clipboard", "-t", "text/uri-list", "-o"],
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=3,
                )
                return result.returncode == 0 and source.as_uri().encode() in result.stdout

            screen.wait("file clipboard ready", copied, timeout=8)
            screen.click("粘贴文件")
            screen.see("确认发送")
            screen.click("取消", exact=True)
            assert not destination.exists()
            screen.click("粘贴文件")
            screen.click("确认发送")
        finally:
            clip.terminate()
    screen.wait("cross-screen file content", lambda: destination.is_file() and destination.read_bytes() == source.read_bytes())
    print("PASS Shift+edge, cancel, authorized file transfer, confirmed contents", flush=True)
    check_view_drops(screen, win, root, host, enable_sharing)
    screen.click("123456789", exact=True)
    move(1150, 450)
    time.sleep(0.2)
    move(1199, 450)
    screen.wait("capture before disconnect", lambda: pointer() == (600, 450), timeout=5)
    return pointer


def delay_id_relay(port, one_way_ms, nat):
    # Delay only the signed TCP relay in the isolated network. The client
    # and host share lo in the simple test and use separate NICs with NAT.
    tc = shutil.which("tc", path="/usr/sbin:/usr/bin:/sbin:/bin")
    if not tc:
        raise RuntimeError("iproute2 tc is required for relay delay")
    checks = []
    dev = "id0" if nat else "lo"
    for namespace in (["client", "host"] if nat else [None]):
        cmd = ["ip", "netns", "exec", namespace, tc] if namespace else [tc]
        run([*cmd, "qdisc", "add", "dev", dev, "root", "handle", "1:", "prio",
             "bands", "3", "priomap", *(["0"] * 16)])
        run([*cmd, "qdisc", "add", "dev", dev, "parent", "1:3", "handle", "30:",
             "netem", "delay", f"{one_way_ms}ms"])
        for field in ("sport", "dport"):
            run([*cmd, "filter", "add", "dev", dev, "protocol", "ip", "parent", "1:",
                 "prio", "1", "u32", "match", "ip", "protocol", "6", "0xff",
                 "match", "ip", field, str(port), "0xffff", "flowid", "1:3"])
        checks.append([*cmd, "-s", "-j", "qdisc", "show", "dev", dev])
    return checks


def exercise_clock_steps(screen, remote_display, host):
    """Step CLOCK_REALTIME while a real desktop has outstanding SCTP data."""
    from video_bench import animation

    origin = host.call("fixture_clock_offset")

    def step(offset):
        staged = host.clock_file.with_suffix(".new")
        staged.write_text(f"{offset / 1000:+.3f}\n")
        staged.replace(host.clock_file)
        measured = host.call("fixture_clock_offset") - origin
        assert abs(measured - offset) < 60, f"clock step {offset} ms measured {measured} ms"

    with animation(640, 480, display=remote_display):
        # Roll back 407, 498 and 808 ms while SCTP is waiting for acknowledgements.
        for offset in (-407, -905, -1713, 1500):
            time.sleep(0.45)
            step(offset)
        # Cross ICE's idle deadline repeatedly so a successful incoming packet
        # between the clock change and one connectivity check cannot hide a bug.
        for n in range(1, 160):
            time.sleep(0.025)
            step(n * 45_000)
        step(0)
    run(["xsetroot", "-display", remote_display, "-solid", "#415ae2"])
    screen.wait("fresh video after clock steps",
                lambda: frame_hits(screen.sample()[1], (65, 90, 226)) > 250, timeout=6)


def exercise_packet_loss(screen, remote_display, root, mode):
    """Drop single packets or pairs of large datagrams on the isolated video path."""
    from PIL import Image

    period, positions = LOSS_MODES[mode]
    gateway = ["ip", "netns", "exec", "gw-host", "nft"]
    run([*gateway, "add", "rule", "ip", "fixture", "direct", "iifname", "lan0",
         "ip", "daddr", "192.0.2.20", "udp", "length", ">", "1000",
         "numgen", "inc", "mod", str(period), positions, "counter", "drop"])
    logs = Path.home() / ".local/share/logs"

    def repaired():
        markers = set()
        for file in logs.rglob("*.log"):
            markers.update(re.findall(rb"DirectDesk recovered datagram via (NACK|FEC)", file.read_bytes()))
        return markers

    # Alternating textured frames keep groups full, including on software
    # encoders. Only check the fixed diagnostic markers from this fixture.
    bitmap = root / "pattern.xbm"
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline and len(repaired()) != 2:
        Image.frombytes("1", (256, 256), os.urandom(8192)).save(bitmap)
        run(["xsetroot", "-display", remote_display, "-bitmap", bitmap])
        time.sleep(0.14)

    rules = json.loads(run([*gateway, "-j", "list", "chain", "ip", "fixture", "direct"]))
    dropped, = [expr["counter"]["packets"] for item in rules["nftables"]
                for expr in item.get("rule", {}).get("expr", []) if "counter" in expr]
    markers = repaired()
    print(f"Loss fixture dropped {dropped} large datagrams, "
          f"NACK={b'NACK' in markers}, FEC={b'FEC' in markers}", flush=True)
    assert dropped >= (2 if mode == "ice-nat-burst" else 1) and len(markers) == 2
    run(["xsetroot", "-display", remote_display, "-solid", "#415ae2"])
    screen.wait("fresh video on lossy direct path",
                lambda: frame_hits(screen.sample()[1], (65, 90, 226)) > 250, timeout=6)


def close_video_window(client, win):
    started = time.monotonic()
    run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
    code = client.wait(timeout=8)
    elapsed = time.monotonic() - started
    assert code == 0 and not visible_windows(client.pid)
    return elapsed


def private(binary, bundle, managed, id_mode, outage, video, relay_delay_ms, video_rtt_ms, video_fps,
            video_fullscreen, video_seconds):
    assert [n for _, n in socket.if_nameindex()] == ["lo"]
    ice = id_mode in ICE_MODES
    nat = id_mode in NAT_MODES
    if ice:
        if str(os.stat("/proc/self/ns/net").st_ino) == os.environ.get("DIRECTDESK_LAB_PARENT_NET", "") or not os.environ.get("DIRECTDESK_LAB_PARENT_NET"):
            raise RuntimeError("isolated ICE network required")
        def enable_direct():
            run(["ip", "link", "add", "ice0", "type", "dummy"])
            run(["ip", "addr", "add", "192.0.2.21/24", "dev", "ice0"])
            run(["ip", "link", "set", "ice0", "up"])

        if not nat and id_mode != "ice-blocked":
            enable_direct()
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    if id_mode in ("ice-nat-host-alias", "ice-nat-rotate"):
        # Apply limits only to the isolated fixture and its children.
        limit = 640 if id_mode == "ice-nat-rotate" else 256
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(limit, soft) if soft != resource.RLIM_INFINITY else limit, hard))
    os.umask(0o077)
    with tempfile.TemporaryDirectory(
        dir="/tmp"
    ) as tmp, contextlib.ExitStack() as stack:
        if id_mode in ("paired", "trusted"):
            # The host and viewer share one test loopback. Keep the core's
            # metadata listener port out of the ephemeral client pool until
            # the receiving owner enables trusted access.
            metadata_port = stack.enter_context(socket.socket())
            metadata_port.bind(("127.0.0.1", 41110))
        if nat:
            import nat_lab
            nat_lab.desktop_network(stack, client_tun=id_mode in ("ice-nat-tun", "ice-nat-pmp"),
                                    backup=id_mode in ("ice-nat-backup", *EGRESS_MODES),
                                    profile=id_mode in PROFILE_MODES, tcp=id_mode in (*TCP_MODES, "ice-nat-tcp-off"))
            if (id_mode == "ice-nat-quality" and video) or id_mode in ("ice-nat-clock", "ice-nat-recovery"):
                rtt_ms = video_rtt_ms if video else 40
                print("LAB simulated direct RTT (ms)", rtt_ms, flush=True)
                for side in ("host", "client"):
                    run(["ip", "netns", "exec", "gw-" + side, "tc", "qdisc", "add", "dev",
                         "wan0", "root", "netem", "delay", f"{rtt_ms * 500}us"])
            if id_mode in ("ice-nat-cgnat", "ice-nat-random"):
                for side in nat_lab.GATEWAYS:
                    nat_lab.access_nat(side, randomize=id_mode == "ice-nat-random")
            if id_mode == "ice-nat-alt":
                nat_lab.competing_desktop_paths()
            if id_mode in (*CAMPUS_MODES, "ice-nat-campus-off"):
                nat_lab.campus_paths(stack, background, rewrite=id_mode == "ice-nat-campus",
                                     block_stun=id_mode == "ice-nat-campus-local")
            elif id_mode in (*LEASE_MODES, *BLOCKED_LEASE_MODES):
                if id_mode == "ice-nat-hotspot":
                    nat_lab.hotspot()
                elif id_mode == "ice-nat-host-lease":
                    nat_lab.crowded_interfaces()
                routers = {"ice-nat-random": None, "ice-nat-occupied": "occupied", "ice-nat-pcp": "pcp",
                           "ice-nat-pmp-lease": "pmp-lease", "ice-nat-denied": "denied",
                           "ice-nat-stale": "stale", "ice-nat-owner": "owner"}
                nat_lab.symmetric_paths(stack, background,
                                        name="host" if id_mode in HOST_LEASES else "client",
                                        kind=routers.get(id_mode, "lease"))
                if id_mode != "ice-nat-unreachable":
                    nat_lab.allow_peer_traffic()
            elif id_mode == "ice-nat-uplink-off":
                nat_lab.no_stun_paths(stack, background, both=False, client_only=True)
                nat_lab.allow_peer_traffic()
            elif id_mode == "ice-nat-tcp-off":
                nat_lab.simultaneous_tcp()
                nat_lab.allow_peer_traffic()
                for side, other in (("client", "host"), ("host", "client")):
                    # Keep the STUN servers reachable. Count outgoing SYNs too.
                    prefix = ["ip", "netns", "exec", "gw-" + side, "nft", "insert", "rule",
                              "ip", "fixture", "direct", "ip", "daddr", nat_lab.GATEWAYS[other]]
                    run([*prefix, "ip", "protocol", "udp", "drop"])
                    run([*prefix, "ip", "protocol", "tcp", "counter"])
            elif id_mode in RACING_NAT_MODES:
                if id_mode in LIVE_NAT_MODES:
                    # Only ordinary IPv4 paths are available on this link.
                    pass
                elif id_mode == "ice-nat-tcp6":
                    nat_lab.competing_desktop_paths(ipv6=True, tcp=True)
                elif id_mode in TCP_MODES:
                    nat_lab.simultaneous_tcp()
                    if id_mode == "ice-nat-tcp-only":
                        nat_lab.no_stun_paths(stack, background, both=True)
                        for side in nat_lab.GATEWAYS:
                            run(["ip", "netns", "exec", "gw-" + side, "nft", "insert", "rule",
                                 "ip", "fixture", "forward", "ip", "protocol", "udp", "drop"])
                elif id_mode in POOL_MODES:
                    nat_lab.dual_pool_gateways(rotate=id_mode == "ice-nat-rotate")
                elif id_mode in STRIDE_MODES:
                    nat_lab.stride_gateways(id_mode)
                elif id_mode in ALIAS_MODES:
                    nat_lab.reciprocal_gateways(ALIAS_MODES[id_mode])
                    if id_mode == "ice-nat-two":
                        # The stable side only hears two distinct STUN servers.
                        # It must collect two independent samples before the
                        # variable peer can use its reciprocal candidate.
                        run(["ip", "netns", "exec", "gw-host", "nft", "insert", "rule",
                             "ip", "fixture", "forward", "iifname", "wan0",
                             "ip", "saddr", nat_lab.LOSSY_STUN, "udp", "sport", "3478", "drop"])
                elif id_mode == "ice-nat-sync":
                    nat_lab.narrow_window()
                elif id_mode == "ice-nat-split":
                    nat_lab.split_egress()
                elif id_mode in EGRESS_MODES:
                    nat_lab.translated_blocks(multi_egress=id_mode in CARRIER_MODES)
                elif id_mode in BLOCK_MODES:
                    nat_lab.restrict_mappings(require_backup=id_mode == "ice-nat-backup",
                                              cold_start=id_mode == "ice-nat-cold")
                elif id_mode in ROUTER_MODES:
                    nat_lab.no_stun_paths(stack, background, both=id_mode == "ice-nat-pmp")
                else:
                    nat_lab.competing_desktop_paths(ipv6=True, fast_ipv6=id_mode in ("ice-nat-v6", *MULTI_V6_MODES),
                                                    stun_only=HANDSHAKE_MODES.get(id_mode))
                if id_mode in MULTI_V6_MODES:
                    nat_lab.crowded_interfaces()
                    if id_mode == "ice-nat-v6-backup":
                        nat_lab.competing_ipv6_prefixes()
                elif id_mode != "ice-nat-dtls4":
                    nat_lab.allow_peer_traffic()
        client_ns = ["ip", "netns", "exec", "client"] if nat else []
        run(
            ["gnome-keyring-daemon", "--unlock", "--components=secrets"],
            input=secrets.token_bytes(20).hex().encode(),
        )
        run(
            [
                "gsettings",
                "set",
                "org.gnome.desktop.interface",
                "toolkit-accessibility",
                "true",
            ]
        )
        root = Path(tmp)
        bins = bundle / "sidecar"
        background(stack, ["openbox"])
        remote_display = ":70"
        background(
            stack,
            [
                "Xvfb",
                remote_display,
                "-screen",
                "0",
                (video or "640x480") + "x24",
                "-ac",
                "-noreset",
                "-nolisten",
                "tcp",
            ],
        )
        wait("receiver display", lambda: Path("/tmp/.X11-unix/X70").exists())
        if id_mode == "ice-nat-recovery":
            # This display is an isolated Xvfb. Give it one additional real XRandR mode.
            run(["xrandr", "--display", remote_display, "--newmode", "512x384",
                 "20", "512", "536", "592", "672", "384", "385", "388", "405"])
            run(["xrandr", "--display", remote_display, "--addmode", "screen", "512x384"])
        local_display = os.environ["DISPLAY"]
        os.environ["DISPLAY"] = remote_display
        try:
            if managed and id_mode:
                host = Instance(stack, root, "host", binary, bins, "receiver-service")
                display = Instance(stack, root, "display", binary, bins, "receiver-agent")
            else:
                host = display = Instance(stack, root, "host", binary, bins, manual_routes=outage,
                                          nat=nat, clock_steps=id_mode == "ice-nat-clock")
            run(["xsetroot", "-solid", "#cc269c"])
        finally:
            os.environ["DISPLAY"] = local_display

        if id_mode == "guest":
            host.call("fixture_files")
        if not nat:
            invite = host.call(
                "pair_create",
                network={
                    "network_name": "ui-private-lab",
                    "signaling": "lan",
                    "relay_urls": [],
                },
                name="FixtureReceiver",
            )
            wait(
                "receiver online",
                lambda: host.call("status")["runtime"]["phase"] == "online",
            )
            config = (host.dir / "profile/config.toml").read_text()
            host.uuid = re.search(r'^node_id = "([a-f0-9-]+)"', config, re.M)[1]
        if outage:
            relay = Instance(stack, root, "relay", binary, bins, manual_routes=True)
            relay.call("pair_join", code=invite, name="FixtureRelay")
            wait("relay online", lambda: relay.call("status")["runtime"]["phase"] == "online")
            relayfd = os.pidfd_open(relay.node()[0])
            stack.callback(os.close, relayfd)
            cfg = (relay.dir / "profile/config.toml").read_text()
            relay_port = int(re.search(r'"tcp://0\.0\.0\.0:(\d+)"', cfg)[1])
            standby = stack.enter_context(relay_link(relay_port, 25))
            former = host.node()[0]
            host.call("set_signaling", mode="self-hosted", relays=[f"tcp://127.0.0.1:{standby}"], transport="kcp")
            wait("host switched to relay mode", lambda: host.node()[0] != former)
            wait("host online", lambda: host.call("status")["runtime"]["phase"] == "online")
            invite = host.call("pair_code")
        if not ice:
            host.call("set_controlled", enabled=True)
        if not nat:
            hostfd = os.pidfd_open(host.node()[0])
            stack.callback(os.close, hostfd)

        # A copy of the exact runner resolves the bundle relative to its real path.
        # Exercise the installed Linux agent's LAN listener policy in a private mount.
        app = Path("/usr/local/directdesk") if managed else root / "bundle"
        app.mkdir()
        shutil.copy2(bundle / "directdesk", app / "directdesk")
        (app / "sidecar").mkdir()
        cli = app / "sidecar/easytier-cli"
        if id_mode == "fallback":
            # Refuse only the test client's new desktop forward, after discovery.
            cli.write_text(
                '#!/bin/sh\nset -eu\n'
                'case " $* " in *" port-forward add tcp "*":21128 "*) '
                ': > "$FIXTURE_PID_FILE.blocked"; exit 1;; esac\n'
                'exec "$FIXTURE_CLI" "$@"\n'
            )
            cli.chmod(0o700)
        else:
            cli.symlink_to(bins / "easytier-cli")
        wrapper = app / "sidecar/easytier-core"
        wrapper.write_text(
            '#!/bin/sh\numask 077\nprintf "%s\\n" "$$" > "$FIXTURE_PID_FILE"\n'
            'printf "%s\\n" "$4" > "$FIXTURE_PID_FILE.rpc"\n'
            + (MANUAL_ROUTES if outage else "") + 'exec "$FIXTURE_CORE" "$@"\n'
        )
        wrapper.chmod(0o700)
        client_config = root / "client-config"
        fake_mihomo(stack, client_config)
        if not managed or id_mode:
            defaults = client_config / "directdesk" / "DirectDesk_default.toml"
            defaults.parent.mkdir(exist_ok=True)
            settings = '[options]\nshow_quality_monitor = "Y"\n'
            if video:
                settings += 'view_style = "adaptive"\n'
            defaults.write_text(settings)
            # No physical adapter exists in this namespace to generate an ID.
            (defaults.parent / "DirectDesk.toml").write_text('id = "321654987"\n')
        if id_mode:
            authority = display.call("fixture_id_service", race=id_mode == "native", ice=ice, nat=nat,
                                     lease=id_mode in HOST_LEASES, profile=id_mode in PROFILE_MODES,
                                     tcp_observer=id_mode in TCP_OBSERVED,
                                     override_relay=id_mode == "ice-nat-quality" and not video)
            directory = "198.18.0.1" if nat else "127.0.0.1"
            if id_mode in TCP_OBSERVED:
                directory = nat_lab.WAN
                sides = ["client"] if id_mode == "ice-nat-tcp-mixed" else list(nat_lab.GATEWAYS)
                observations = nat_lab.tcp_observer(stack, authority["port"], translated=sides)
            stun = nat_lab.LOSSY_STUN if nat else "127.0.0.1"
            servers = f"stun:{stun}:3478"
            if id_mode == "ice-nat-blocks":
                # The first URL is dead. The usable responder drops the first
                # packet, so the low block must wait for a verified mapping.
                servers = f"stun:{stun}:3479,{servers}"
            elif id_mode in (*PROFILE_MODES, "ice-nat-sync", "ice-nat-backup", "ice-nat-cold", *EGRESS_MODES):
                servers = f"stun:{nat_lab.WAN}:3478,stun:{nat_lab.OTHER}:3478"
                if id_mode == "ice-nat-egress-missing":
                    # A third configured endpoint can be unreachable. Preserve
                    # the alternate translation even in that configuration.
                    servers += f",stun:{nat_lab.LOSSY_STUN}:3479"
                elif id_mode in (*PROFILE_MODES, *CARRIER_MODES) and id_mode != "ice-nat-two-only":
                    servers += f",stun:{nat_lab.LOSSY_STUN}:3478"
            if id_mode in ("ice", *CLICK_MODES, *RACING_NAT_MODES):
                # A fast local trial can finish between first paint and
                # screenshot sampling. Hold just the candidate's preview.
                display.call("fixture_hold_preview", enabled=True)
            if relay_delay_ms:
                delay_checks = delay_id_relay(authority["relay"], relay_delay_ms, nat)
            if id_mode in CLICK_MODES:
                # Exercise the managed-directory defaults shipped with Guest.
                # Only the isolated mount can receive this ephemeral public key.
                settings = Path("/etc/directdesk")
                assert os.path.ismount(settings) and not list(settings.iterdir())
                settings.chmod(0o755)
                (settings / "id.json").write_text(json.dumps({
                    "server": f'{directory}:{authority["port"]}', "key": authority["authority"],
                }))
            elif ice:
                (client_config / "directdesk/DirectDesk_local.toml").write_text(
                    '[options]\nenable-webrtc = "Y"\n'
                    + ('allow-directdesk-id-uplink = "Y"\n' if id_mode in ("ice-nat-tun", "ice-nat-pmp", "ice-nat-tcp-only") else '')
                    + ('enable-tcp-punch = "N"\n' if id_mode == "ice-nat-tcp-off" else '')
                    + ('enable-directdesk-id-campus = "N"\n' if id_mode == "ice-nat-campus-off" else '')
                    + ('allow-directdesk-id-mapping = "Y"\n'
                       if id_mode in PRESET_MAPPING else '')
                )
            if id_mode == "native":
                (client_config / "directdesk/DirectDesk_local.toml").write_text(
                    '[options]\nenable-udp-punch = "Y"\nenable-tcp-punch = "Y"\nenable-webrtc = "N"\n'
                )
            options = "[options]\n"
            if id_mode not in CLICK_MODES:
                options += (f'custom-rendezvous-server = "{directory}:{authority["port"]}"\n'
                            f'key = "{authority["authority"]}"\n')
            if ice:
                options += f'ice-servers = "{servers}"\n'
            (client_config / "directdesk" / "DirectDesk2.toml").write_text(options)
        nvenc_recovery = id_mode == "ice-nat-recovery" and "DIRECTDESK_LAB_REQUIRE_HW" in os.environ
        if (id_mode == "ice-nat-quality" and video) or nvenc_recovery:
            # Force the same codec for each controlled RTT comparison.
            test_peers = client_config / "directdesk/peers"
            test_peers.mkdir(exist_ok=True)
            (test_peers / "123456789.toml").write_text(
                '[info]\nplatform = "Linux"\nusername = "fixture"\nhostname = "test"\n'
                '[options]\ncodec-preference = "h264"\n'
            )
        if id_mode in (*SAVED_RELAY_MODES, "native"):
            folder = "peers"
            if id_mode in CLICK_MODES:
                folder += "-" + hashlib.sha256(authority["authority"].encode()).hexdigest()
            peers = client_config / "directdesk" / folder
            peers.mkdir(exist_ok=True)
            saved_peer = peers / "123456789.toml"
            saved_peer.write_text(
                'direct_failures = 1\n[info]\nplatform = "Linux"\nusername = "fixture"\nhostname = "test"\n'
                + ('[options]\nforce-always-relay = "Y"\nroute-fixture = "keep"\n'
                   if id_mode in SAVED_RELAY_MODES else '')
            )
            if id_mode == "ice-click-forced":
                # Same numeric ID in a different directory must stay untouched.
                other_peer = client_config / "directdesk/peers/123456789.toml"
                other_peer.parent.mkdir(exist_ok=True)
                other_peer.write_bytes(saved_peer.read_bytes())
                original = other_peer.read_bytes()
        downloads = Path.home() / "Downloads"
        downloads.mkdir(exist_ok=True)
        (client_config / "user-dirs.dirs").write_text(
            'XDG_DOWNLOAD_DIR="$HOME/Downloads"\n'
        )
        env = dict(
            os.environ,
            XDG_CONFIG_HOME=str(client_config),
            XDG_DATA_HOME=str(root / "data"),
            FIXTURE_PID_FILE=str(root / "client.pid"),
            FIXTURE_CORE=str(bins / "easytier-core"),
            FIXTURE_CLI=str(bins / "easytier-cli"),
            GDK_BACKEND="x11",
            XDG_SESSION_TYPE="x11",
            LIBGL_ALWAYS_SOFTWARE="1",
            GTK_MODULES="atk-bridge",
        )
        if id_mode == "guest":
            # A shared home can make the sender mistake its own file for an upload.
            local_home = root / "sender-home"
            local_home.mkdir()
            (local_home / "Downloads").mkdir()
            env["HOME"] = str(local_home)
        if id_mode == "native":
            # The viewer loads the fixture only inside this disposable namespace.
            pad = root / "controller"
            pad.mkdir()
            run(["gcc", "-std=c11", "-fPIC", "-shared", "-Wall", "-Werror",
                 HERE.parent / "fixtures/controller.c", "-o", pad / "libSDL2-2.0.so.0"])
            env["LD_LIBRARY_PATH"] = os.pathsep.join(filter(None, [str(pad), env.get("LD_LIBRARY_PATH")]))
        activate_accessibility()
        if managed:
            stale = client_config / "directdesk" / "DirectDesk2.toml"
            stale.parent.mkdir(exist_ok=True)
            if not id_mode:
                stale.write_text('[options]\ndirect-server = "Y"\ndirect-access-port = "21118"\n')
            service = background(stack, [app / "directdesk", "--service"], env)
            wait("protected service listener", lambda: Path("/tmp/DirectDesk-service/ipc_service").is_socket())
            # The sandbox has no logind seat to launch the display agent.
            agent = background(stack, [app / "directdesk", "--server"], env)
            wait("display agent IPC", lambda: Path("/tmp/DirectDesk-0/ipc").is_socket())
        client = background(stack, [*client_ns, app / "directdesk"], env)
        screen = Screen(client)

        def windows():
            return visible_windows(client.pid)

        win = screen.wait("main window", lambda: next(iter(windows()), None))
        run(
            ["xdotool", "windowsize", win, "1100", "800", "windowmove", win, "10", "10"]
        )
        screen.see("远程控制")
        if id_mode == "ice-nat-quality" and not video:
            # Install a custom relay using only the GUI. The signed directory
            # deliberately advertises an unused endpoint for this session.
            screen.click("代理与加速")

            def low_latency_checked():
                return screen.see("低延迟显示", exact=True).getState().contains(screen.at.STATE_CHECKED)

            restart_hint = "退出并重新打开主界面后生效"
            assert not low_latency_checked() and not screen.find(restart_hint)
            screen.click("低延迟显示", exact=True)
            screen.see(restart_hint)
            assert low_latency_checked()
            screen.click("低延迟显示", exact=True)
            screen.wait("display change reverted", lambda: not screen.find(restart_hint), timeout=5)
            assert not low_latency_checked()
            screen.click("低延迟显示", exact=True)
            screen.see(restart_hint)
            screen.click("自定义 ID 与中继")

            def edit_relay(value):
                def relay_input():
                    return next((node for node in screen.nodes()
                                 if node.name == "中继服务器" and node.getState().contains(screen.at.STATE_EDITABLE)), None)

                field = screen.wait("relay editor", relay_input, timeout=5)
                x, y, w, h = field.queryComponent().getExtents(screen.at.WINDOW_COORDS)
                run(["xdotool", "windowactivate", "--sync", win, "mousemove", "--window", win,
                     str(x + w // 2), str(y + h // 2), "click", "1", "sleep", "0.15"])
                run(["xdotool", "key", "--clearmodifiers", "ctrl+a"])
                run(["xdotool", "type", "--clearmodifiers", "--delay", "20", "--file", "-"],
                    input=value.encode())
                screen.wait("relay address entered", lambda: relay_input().queryText().getText(0, -1) == value, timeout=6)

            edit_relay("bad:0")
            screen.click("保存 ID 与中继")
            screen.see("请填写有效的中继地址")
            # The offered node refuses connections. The alternate only accepts
            # a fresh ID-coordinated UUID. A duplicate does not add a node.
            edit_relay(f'{directory}:1, {directory}:{authority["relay"]}, {directory}:1')
            screen.click("保存 ID 与中继")
            screen.see("已选择自建服务")
            assert not screen.find("手机扫码配置"), "restart required before sharing a new directory"
            run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
            assert client.wait(timeout=20) == 0
            client = background(stack, [*client_ns, app / "directdesk"], env)
            screen = Screen(client)
            win = screen.wait("reopened window", lambda: next(iter(windows()), None))
            run(["xdotool", "windowsize", win, "1100", "800", "windowmove", win, "10", "10"])
            screen.see("输入对方 ID")
            screen.click("代理与加速")
            assert low_latency_checked() and not screen.find(restart_hint)
            from pyzbar.pyzbar import ZBarSymbol, decode

            def scanned():
                return decode(screen.screenshot(), symbols=[ZBarSymbol.QRCODE])

            screen.click("手机扫码配置")
            screen.see("仅含 ID 服务器")
            codes = screen.wait("rendered mobile setup", scanned, timeout=6)
            assert len(codes) == 1 and codes[0].data.startswith(b"config=")
            assert json.loads(codes[0].data[7:]) == {
                "host": f'{directory}:{authority["port"]}', "relay": f"{directory}:1",
                "key": authority["authority"], "api": "",
            }
            screen.click("隐藏配置码")
            screen.wait("code cleared", lambda: not scanned(), timeout=5)
            screen.click("手机扫码配置")
            screen.see("隐藏配置码")
            screen.click("远程控制", exact=True)
            screen.click("代理与加速")
            screen.see("手机扫码配置")
            assert not scanned()
            print("PASS rendered phone configuration, first relay, manual hide and page change", flush=True)
            screen.click("低延迟显示", exact=True)
            screen.see(restart_hint)
            assert not low_latency_checked()
            screen.click("远程控制", exact=True)
            print("PASS display preference toggle, revert, persistence and reset", flush=True)
            print("PASS custom relay validation, save and restart", flush=True)
        check_activation_bus(client)
        screen.see("输入对方 ID")
        assert sum("输入对方 ID" in (node.name or "") for node in screen.nodes()) == 1
        assert screen.find("DirectLink", exact=True) is None
        assert screen.find("代理与加速") is not None
        assert not any("directlink-" in (node.name or "").lower() for node in screen.nodes())
        print("PASS single home, one ID field and no internal targets", flush=True)
        if not managed:
            screen.see("321654987", exact=True)
            screen.click("复制 ID")
            assert run(["xclip", "-selection", "clipboard", "-o"]).strip() == b"321654987"
            run(["xdotool", "windowactivate", "--sync", win])
            screen.focus_editor(win, "输入对方 ID")
            run(["xdotool", "key", "--clearmodifiers", "ctrl+v"])

            def id_pasted():
                return screen.editor_text("输入对方 ID") == "321654987"

            screen.wait("ID pasted", id_pasted, timeout=10)
            run(["xdotool", "key", "--clearmodifiers", "Return"])
            screen.see("这是本机 ID")
            assert not (root / "client.pid").exists()
            print("PASS unpaired ID display, copy, keyboard submit and local self-connection guard", flush=True)
        if managed:
            screen.see("后台服务托管")
            assert agent.poll() is None
            reserve_rustdesk_ports(stack)
            print("PASS installed agent leaves both standalone RustDesk ports free", flush=True)
        def relay_active():
            return bool(run([*display.prefix, "ss", "-Hnt", "state", "established",
                             "sport", "=", f':{authority["relay"]}']).strip())

        def standby_bytes():
            stats = run([*display.prefix, "ss", "-Hnti", "state", "established",
                         "sport", "=", f':{authority["relay"]}'])
            amounts = re.findall(rb"bytes_(?:sent|received):(\d+)", stats)
            assert len(amounts) >= 2, "missing authenticated standby"
            return sum(map(int, amounts))

        def connect_id(*, approval=False):
            if id_mode in SAVED_RELAY_MODES:
                assert 'force-always-relay = "Y"' in saved_peer.read_text()
            screen.focus_editor(win, "输入对方 ID")
            run(["xdotool", "key", "--clearmodifiers", "ctrl+a"])
            run(["xdotool", "type", "--clearmodifiers", "--delay", "35", "123 456 789"])
            # AT-SPI can retain a placeholder-only text interface after switching
            # pages. Select and copy just the synthetic ID to verify real input.
            run(["xdotool", "key", "--clearmodifiers", "ctrl+a", "ctrl+c"])
            screen.wait("synthetic device ID entered", lambda:
                        run(["xclip", "-selection", "clipboard", "-o"]).strip() == b"123 456 789",
                        timeout=8)
            if approval:
                screen.click("更多方式")
                screen.click("请求对方确认", exact=True)
            else:
                run(["xdotool", "key", "--clearmodifiers", "Return"])

        def password_login():
            screen.see("输入访问密码")
            screen.see("在这台设备上记住密码", exact=True)
            screen.focus_editor(win, "访问密码输入框")
            run(["xdotool", "sleep", "0.25", "key", "--clearmodifiers", "ctrl+a"])
            run(["xdotool", "type", "--clearmodifiers", "--delay", "80", "--file", "-"],
                input=display.call("fixture_password").encode())
            run(["xdotool", "sleep", "0.2", "key", "--clearmodifiers", "Return"])
            screen.wait("password dialog closed", lambda: screen.find("在这台设备上记住密码", exact=True) is None, timeout=30)
            print("PASS password prompt and submission",flush=True)

        def check_pointer(measure=None, *, video_pressure=False):
            center = int(video.split("x")[0]) // 2 if video else 320
            # Only the fixture displays are visible in this network/mount namespace.
            # Verify two distinct mouse positions, even if the host initially happened
            # to have the cursor at one of them. Do not log window or pointer data.
            def remote_x():
                pos = run(["xdotool", "getmouselocation", "--shell"],
                          env=dict(os.environ, DISPLAY=remote_display))
                return int(re.search(rb"^X=(\d+)$", pos, re.M)[1])

            geometry = run(["xdotool", "getwindowgeometry", "--shell", win])
            width = int(re.search(rb"^WIDTH=(\d+)$", geometry, re.M)[1])
            height = int(re.search(rb"^HEIGHT=(\d+)$", geometry, re.M)[1])
            def move(direction):
                run(["xdotool", "mousemove", "--window", win,
                     str(width // 2 + 100 * direction), str(height // 2 + 45)])
                return direction * (remote_x() - center) > 20

            if not measure and not video_pressure:
                for direction in (-1, 1):
                    screen.wait("pointer input on receiver", lambda: move(direction), timeout=8)
                return

            # Warm up once before timing. Alternate input and colors so the
            # previous frame or cursor position cannot satisfy the next check.
            direction = -1 if remote_x() >= center else 1
            screen.wait("initial pointer movement", lambda: move(direction), timeout=8)
            input_ms, total_ms = [], []
            for _ in range(16 if video_pressure else 4):
                direction = -direction
                if not video_pressure:
                    colors = screen.sample()[1]
                    color = FRAME_COLORS[1] if frame_hits(colors, FRAME_COLORS[0]) > 250 else FRAME_COLORS[0]
                    assert frame_hits(colors, color) < 250
                started = time.monotonic()
                move(direction)
                while direction * (remote_x() - center) <= 20:
                    if time.monotonic() - started > 8:
                        raise RuntimeError("pointer not received")
                    time.sleep(0.005)
                input_ms.append(round((time.monotonic() - started) * 1000))
                if video_pressure:
                    continue
                run(["xsetroot", "-display", remote_display, "-solid", "#%02x%02x%02x" % color])
                while frame_hits(screen.sample()[1], color) <= 250:
                    if time.monotonic() - started > 12:
                        raise RuntimeError("missing visual response to mouse input")
                    time.sleep(0.005)
                total_ms.append(round((time.monotonic() - started) * 1000))
            if video_pressure:
                print(f"MEASURE pointer input with queued video (ms) {input_ms}", flush=True)
                assert max(input_ms) < 500, "video congestion blocked input"
            else:
                print(f"PASS {measure} input (ms) {input_ms}, pointer to visible response (ms) {total_ms}", flush=True)

        def verify_resumed_relay(before):
            # A solid-color keyframe can fit in fewer than 256 bytes. Prove
            # bidirectional traffic with four distinct moves and repaints.
            assert standby_bytes() > before, "no data on the restored relay"
            check_pointer("restored relay")
            assert screen.find("中继", exact=True)
            assert standby_bytes() > before + 256, "missing desktop traffic on the restored relay"

        if ice or id_mode in ("guest", "native", "approval"):
            mapping_label = "允许 ID 会话临时映射 UDP 端口"
            if id_mode == "ice-nat-revoke":
                screen.click("代理与加速")
                screen.click(mapping_label)
                screen.click("远程控制", exact=True)
                screen.see("输入对方 ID")
            if id_mode in ("approval", *CLICK_MODES):
                host_env = dict(env, DISPLAY=remote_display,
                                XDG_CONFIG_HOME=str(host.dir / "config"),
                                XDG_DATA_HOME=str(host.dir / "data"))
                manager = background(stack, [app / "directdesk", "--cm"], host_env)
                incoming = Screen(manager, display=remote_display)
                incoming.see("等待连接请求")
                request_approval = id_mode in ("approval", "ice-approval")
                connect_id(approval=request_approval)
                screen.see("等待对方确认" if request_approval else "输入访问密码")
                incoming.see("请先核对对方身份")
                if request_approval:
                    assert not screen.find("输入访问密码")
                assert not screen.find("正在尝试 ID 直连")
                assert not screen.find("恢复自动选路")
                assert not screen.find("直连", exact=True)
                assert frame_hits(screen.sample()[1], FRAME_COLORS[0]) < 50
                incoming.click("接受", exact=True)
                incoming.see("断开会话")
                print("PASS native access prompt accepted on the isolated receiving desktop", flush=True)
            elif id_mode == "native":
                screen.see("最近连接")
                screen.click("显示", exact=True)
                screen.see("隐藏", exact=True)
                screen.click("安全与访问")
                screen.click("远程控制", exact=True)
                screen.see("显示", exact=True)
                assert screen.find("隐藏", exact=True) is None
                print("PASS security settings hide the one-time password", flush=True)
                screen.click("123456789", exact=True)
                print("PASS recent device selected without retyping its ID", flush=True)
            else:
                connect_id()
            if id_mode not in ("approval", *CLICK_MODES):
                password_login()
            screen.wait("guest desktop", lambda: frame_hits(screen.sample()[1], FRAME_COLORS[0]) > 250, timeout=90)
            assert windows() == [win] and not (root / "client.pid").exists()
            assert not screen.find("隧道延迟")
            if ice:
                assert relay_active(), "signed relay must deliver the first frame"
                if relay_delay_ms:
                    for query in delay_checks:
                        stats = json.loads(run(query))
                        assert any(q["kind"] == "netem" and q["packets"] > 0 for q in stats)
                    print(f"PASS signed relay carried desktop traffic with {relay_delay_ms} ms one-way delay", flush=True)
                started = time.monotonic()
                if id_mode in ("ice", *CLICK_MODES, *RACING_NAT_MODES):
                    display.call("fixture_hold_preview", enabled=False)
                if id_mode == "ice-blocked":
                    screen.wait("missing mappings leave relay active", lambda: screen.find("双方均无公网映射"), timeout=28)
                    assert relay_active() and windows() == [win]
                    enable_direct()
                    started = time.monotonic()
                    print("PASS missing mappings diagnosed, restoring UDP without reauthentication", flush=True)
                if nat and id_mode not in RACING_NAT_MODES:
                    if relay_delay_ms:
                        check_pointer("relay")
                    if id_mode == "ice-nat-alt":
                        screen.wait("slow ICE notice delivered", lambda: screen.find("直连延迟较高"), timeout=30)
                        screen.see("直连试测")
                        assert not screen.find("稍后重试直连")
                        print("PASS 350 ms ICE path rejected with measured reason on the live relay", flush=True)
                    elif id_mode == "ice-nat-uplink-off":
                        screen.wait("uplink remains private", lambda: screen.find("本机未获得公网映射"), timeout=28)
                    else:
                        screen.wait("both mapped but unreachable", lambda: screen.find("已有映射，直连未通"), timeout=30)
                    assert relay_active() and windows() == [win]
                    assert nat_lab.peer_udp_packets() == [0, 0]
                    if id_mode == "ice-nat-tcp-off":
                        assert nat_lab.peer_packets(tcp=True, outbound=True) == [0, 0]
                        check_pointer()
                        assert relay_active()
                        host.exit()
                        print("PASS disabled TCP trial left the desktop on the signed relay", flush=True)
                        return
                    if id_mode in BLOCKED_LEASE_MODES:
                        events = Path("/tmp/session/lease.events")
                        if id_mode == "ice-nat-occupied":
                            assert events.read_text().splitlines() == ["occupied"] * 3
                        elif id_mode in ("ice-nat-stale", "ice-nat-denied"):
                            assert events.read_text().splitlines() == [id_mode.split("-")[-1], "cleanup"]
                        elif id_mode == "ice-nat-unreachable":
                            wait("failed trial releases its lease",
                                 lambda: events.read_text().splitlines() == ["add", "delete"], timeout=4)
                        else:
                            assert not events.exists()
                        check_pointer()
                        assert relay_active() and windows() == [win]
                        host.exit()
                        print(f"PASS {id_mode} retained the relay without leaving a mapping", flush=True)
                        return
                    started = time.monotonic()
                    if id_mode == "ice-nat-campus-off":
                        assert nat_lab.peer_udp_packets(campus=True) == [0, 0]
                        print("PASS disabled campus route kept the original relay", flush=True)
                    if id_mode == "ice-nat-uplink-off":
                        run(["ip", "netns", "exec", "gw-client", "nft", "flush", "chain", "ip", "fixture", "nostun"])
                        print("PASS default opt-out kept the router WAN private with no local STUN mapping", flush=True)
                    else:
                        nat_lab.allow_peer_traffic()
                        if id_mode == "ice-nat-alt":
                            screen.see("正在试测 IPv4 公网映射")
                        else:
                            print("PASS two mapped NATs kept the signed relay while UDP was blocked", flush=True)
                if id_mode in SAVED_RELAY_MODES:
                    screen.see("中继", exact=True)
                    screen.see("此设备已设置强制中继")
                    screen.see("恢复自动选路")
                    time.sleep(5)
                    assert relay_active() and not screen.find("正在尝试 ID 直连")
                    assert not screen.find("直连", exact=True)
                    assert "force-always-relay" in saved_peer.read_text()
                    check_pointer()
                    if id_mode == "ice-click-forced":
                        assert other_peer.read_bytes() == original
                        # Exercise a failed preference write without touching
                        # another directory or closing the authenticated relay.
                        held = saved_peer.with_suffix(".held")
                        saved_peer.rename(held)
                        saved_peer.mkdir()
                        try:
                            screen.click("恢复自动选路", exact=True)
                            screen.see("选路设置保存失败")
                            assert relay_active() and not screen.find("直连", exact=True)
                            check_pointer()
                        finally:
                            saved_peer.rmdir()
                            held.rename(saved_peer)
                        print("PASS failed settings update kept the same relay available for retry", flush=True)
                    print("PASS saved relay kept desktop traffic on the relay until requested", flush=True)
                    screen.click("恢复自动选路", exact=True)
                    started = time.monotonic()

                def switched():
                    if id_mode in RACING_NAT_MODES and id_mode not in HANDSHAKE_MODES:
                        assert not screen.find("直连延迟较高"), "selected a slow path"
                        assert not screen.find("正在试测 IPv4 公网映射"), "missed first nomination"
                        assert not screen.find("已有映射，直连未通"), "missed usable port block"
                    assert not screen.find("在这台设备上记住密码", exact=True)
                    if screen.find("直连", exact=True):
                        return True
                    run(["xsetroot", "-display", remote_display, "-solid", "#cc269c"])
                    return False
                protocol = "TCP" if id_mode in TCP_MODES else "WebRTC"
                screen.wait(f"unpaired live {protocol} switch", switched, timeout=32)
                if id_mode == "ice-nat-early-cut":
                    # Drop both directions without sending a TCP reset or EOF.
                    for side in ("client", "host"):
                        run(["ip", "netns", "exec", side, "nft", "insert", "rule",
                             "inet", "lab", "input", "iifname", "id0", "drop"])
                    check_keyboard(screen, win, remote_display)
                screen.see("直连")
                print(f"PASS unpaired ID switched from relay to {protocol} in {time.monotonic() - started:.2f}s", flush=True)
                if id_mode in SAVED_RELAY_MODES:
                    config = saved_peer.read_text()
                    assert "force-always-relay" not in config
                    assert "route-fixture" in config and "direct_failures = 0" in config
                    assert not screen.find("恢复自动选路")
                    if id_mode == "ice-click-forced":
                        assert other_peer.read_bytes() == original
                        incoming.see("断开会话")
                    print("PASS live automatic route saved for just this directory and peer", flush=True)
                if nat:
                    over_v6 = id_mode in ("ice-nat-v6", "ice-nat-dtls4", "ice-nat-tcp6", *MULTI_V6_MODES)
                    def packets():
                        if id_mode in TCP_MODES:
                            return nat_lab.peer_packets(tcp=True, ipv6=over_v6)
                        return nat_lab.peer_udp_packets(ipv6=over_v6,
                                                        campus=id_mode in CAMPUS_MODES)
                    def check_retained_aliases(node, minimum, limit):
                        side = "gw-" + node
                        rules = json.loads(run(["ip", "netns", "exec", side, "nft", "-j",
                                                "list", "set", "ip", "fixture", "offered"]))
                        ports, = [item["set"].get("elem", []) for item in rules["nftables"] if "set" in item]
                        assert minimum <= len(ports) <= limit, "unexpected number of reciprocal aliases"
                        assert all(isinstance(port, int) and (2048 if id_mode in POOL_MODES else 32768) <= port <= 65535 for port in ports)
                        # Only sockets in this fixture's private network namespace.
                        # On nomination, exactly the winning alias should survive.
                        def retained_aliases():
                            output = run(["ip", "netns", "exec", node,
                                          "ss", "-Huan4"])
                            active = {int(row.split()[3].rsplit(b":", 1)[1])
                                      for row in output.splitlines()}
                            return len(active.intersection(ports))

                        screen.wait("unused UDP aliases closed", lambda: retained_aliases() == 1, timeout=3)
                        print("PASS bounded UDP aliases and release of all except the active socket", flush=True)
                    if id_mode in ALIAS_MODES:
                        check_retained_aliases(ALIAS_MODES[id_mode], 1, 128 if id_mode == "ice-nat-host-alias" else 448)
                    if id_mode in POOL_MODES:
                        for node in nat_lab.GATEWAYS:
                            if id_mode == "ice-nat-rotate":
                                check_retained_aliases(node, 361, 447)
                            else:
                                check_retained_aliases(node, 9, 959)
                    if id_mode == "ice-nat-sync":
                        assert nat_lab.simultaneous_pairs() > 0, "direct traffic missed the first-packet gate"
                        print("PASS opposing first UDP checks crossed within the NAT window", flush=True)
                    before = packets()
                    assert min(before) > 0
                    if id_mode in ("ice-nat-dual", "ice-nat-dtls"):
                        assert min(nat_lab.peer_udp_packets(ipv6=True)) > 0, "IPv6 was never tried"
                idle = standby_bytes()
                run(["xsetroot", "-display", remote_display, "-solid", "#26c888"])
                screen.wait("post-trial video", lambda: frame_hits(screen.sample()[1], FRAME_COLORS[1]) > 250, timeout=15)
                check_pointer("direct" if nat and relay_delay_ms else None)
                if nat:
                    assert all(a > b for a, b in zip(packets(), before))
                    if id_mode in CAMPUS_MODES or id_mode in MULTI_V6_MODES:
                        assert nat_lab.peer_udp_packets() == [0, 0], "unexpected public IPv4 route"
                    path = "IPv6" if over_v6 else "both NAT gateways"
                    if id_mode in TCP_MODES:
                        assert nat_lab.peer_udp_packets() == [0, 0], "unexpected UDP direct path"
                        if id_mode in TCP_OBSERVED:
                            assert observations == set(nat_lab.GATEWAYS.values())
                            print("PASS both peers observed TCP mappings over their own gateway", flush=True)
                        path = "simultaneous IPv6 TCP" if over_v6 else "simultaneous IPv4 TCP"
                    print(f"PASS post-switch traffic over {path} in both directions", flush=True)
                assert not screen.find("在这台设备上记住密码", exact=True)
                assert windows() == [win] and not (root / "client.pid").exists()
                assert 0 <= standby_bytes() - idle <= 256, "desktop payload crossed standby"
                if id_mode == "ice-forced":
                    screen.click("×", exact=True)
                    screen.wait("previous relay retired", lambda: not relay_active(), timeout=15)
                    screen.see("最近连接")
                    screen.click("123456789", exact=True)
                    password_login()
                    screen.wait("recent peer automatically returns to direct", switched, timeout=32)
                    assert not screen.find("恢复自动选路")
                    check_pointer()
                    print("PASS recent device returns to direct after reopening the desktop", flush=True)
                if id_mode == "ice-nat-clock":
                    exercise_clock_steps(screen, remote_display, host)
                    check_pointer("clock recovery")
                    assert screen.find("直连", exact=True)
                    assert 0 <= standby_bytes() - idle <= 256, "clock correction caused fallback"
                    print("PASS wall-clock steps preserved direct video and input", flush=True)
                if id_mode in LOSS_MODES:
                    exercise_packet_loss(screen, remote_display, root, id_mode)
                    check_keyboard(screen, win, remote_display)
                    check_pointer("lossy direct")
                    assert screen.find("直连", exact=True)
                    assert 0 <= standby_bytes() - idle <= 256
                    print("PASS loss repair kept video, keyboard and pointer on direct UDP", flush=True)
                if id_mode == "ice-nat-no-backup":
                    # Shut down this fixture's signed TCP relay, leaving ICE intact.
                    run([*display.prefix, "ss", "-K", "-nt", "sport", "=", f':{authority["relay"]}'])
                    screen.wait("relay lost", lambda: not relay_active(), timeout=5)
                    check_pointer("standalone direct")
                    check_keyboard(screen, win, remote_display)
                    assert screen.find("直连", exact=True)
                    print("PASS desktop remained direct after losing standby", flush=True)
                if id_mode in TCP_MODES:
                    from video_bench import animation, recovery_marker
                    with recovery_marker(win) as painted, animation(640, 480, display=remote_display, hz=60) as mark:
                        time.sleep(0.8)
                        assert not painted(), "motion marker visible before TCP loss"
                        started = time.monotonic()
                        for side in ("client", "host"):
                            if over_v6:
                                run(["ip", "netns", "exec", side, "nft", "insert", "rule",
                                     "inet", "lab", "input", "iifname", "path0", "ip6", "nexthdr", "tcp", "drop"])
                            else:
                                run(["ip", "netns", "exec", "gw-" + side, "nft", "insert", "rule",
                                     "ip", "fixture", "direct", "ip", "protocol", "tcp", "drop"])
                        mark()
                        screen.wait("TCP video resumed after blackout", painted, timeout=6, interval=0.002)
                        first = time.monotonic() - started
                        screen.wait("full TCP recovery marker", lambda: frame_hits(
                            screen.sample()[1], (65, 90, 226)) > 280, timeout=6, interval=0.008)
                        print(f"RECOVERY {id_mode} first_ms={first * 1000:.1f} "
                              f"full_ms={(time.monotonic() - started) * 1000:.1f}", flush=True)
                    screen.wait("recover after direct TCP loss", lambda: screen.find("中继", exact=True), timeout=8)
                    check_pointer("TCP recovery")
                    assert windows() == [win] and relay_active()
                    print("PASS simultaneous TCP loss restored the authenticated relay", flush=True)
                if id_mode == "ice-nat-quality" and video:
                    from interaction_bench import interaction
                    def check_standby(*, toolbar=True):
                        nonlocal idle
                        if toolbar:
                            assert screen.find("直连", exact=True)
                        assert relay_active()
                        current = standby_bytes()
                        assert 0 <= current - idle <= 256, "unexpected traffic on standby"
                        idle = current

                    interaction(screen, display, remote_display, video, win, check_standby,
                                video_fps, fullscreen=video_fullscreen, seconds=video_seconds)
                    check_standby()
                    if video_fullscreen:
                        screen.click("首页", exact=True)
                        screen.see("输入对方 ID")
                        elapsed = close_video_window(client, win)
                        print(f"PASS active ICE decoder window exit in {elapsed:.2f}s", flush=True)
                    else:
                        screen.click("×", exact=True)
                    wait("session closed", lambda: not relay_active(), timeout=12)
                elif id_mode == "ice-nat-quality":
                    # The same login started on a 30 FPS relay. A live route
                    # update must change the capture budget in both directions.
                    def fps():
                        return display.call("fixture_qos")["fps"]

                    screen.wait("direct FPS above the relay cap", lambda: fps() > 30, timeout=10)
                    # Hold back only the fixture host's video direction. Check
                    # the X11 pointer directly, independently of the rendered pixels.
                    from video_bench import animation
                    host_tc = ["ip", "netns", "exec", "gw-host", "tc"]
                    run([*host_tc, "qdisc", "add", "dev", "wan0", "root", "netem", "delay", "35ms",
                         "rate", "2mbit", "limit", "256"])
                    try:
                        with animation(640, 480, display=remote_display, hz=90):
                            time.sleep(0.5)
                            check_pointer(video_pressure=True)
                            stats = json.loads(run([*host_tc, "-s", "-j", "qdisc", "show", "dev", "wan0"]))
                            assert any(q.get("backlog", 0) > 0 for q in stats), "empty video queue"
                        # Deleting netem with queued packets would introduce a
                        # separate loss burst immediately before the RTT test.
                        run([*host_tc, "qdisc", "change", "dev", "wan0", "root", "netem",
                             "delay", "1ms", "rate", "1gbit", "limit", "256"])
                        run(["xsetroot", "-display", remote_display, "-solid", "#29b53d"])
                        screen.wait("video drained", lambda: frame_hits(screen.sample()[1], (41, 181, 61)) > 250,
                                    timeout=8)
                    finally:
                        run([*host_tc, "qdisc", "del", "dev", "wan0", "root"])
                    check_pointer("after congestion")
                    assert screen.find("直连", exact=True)
                    print("PASS fresh relay pairing and input during video backpressure", flush=True)
                    # Keep UDP working but slower than the 100 ms test relay.
                    def delay_path(enabled):
                        for device in ("client", "host"):
                            args = ["ip", "netns", "exec", "gw-" + device, "tc", "qdisc"]
                            if enabled:
                                run([*args, "add", "dev", "wan0", "root", "netem", "delay", "135ms"])
                            else:
                                run([*args, "del", "dev", "wan0", "root"])

                    delay_path(True)
                    time.sleep(1.2)
                    assert screen.find("直连", exact=True), "premature switch on transient delay"
                    screen.wait("faster standby selected", lambda: screen.find("中继", exact=True), timeout=12)
                    screen.wait("relay FPS cap restored", lambda: fps() <= 30, timeout=5)
                    delay_path(False)
                    run(["xsetroot", "-display", remote_display, "-solid", "#415ae2"])
                    screen.wait("fresh video after quality migration",
                                lambda: frame_hits(screen.sample()[1], (65, 90, 226)) > 250, timeout=6)
                    verify_resumed_relay(idle)
                    screen.wait("same desktop returns to direct", switched, timeout=32)
                    assert windows() == [win] and not screen.find("输入访问密码")
                    check_pointer("low delay restored")
                    screen.wait("direct FPS restored", lambda: fps() > 30, timeout=14)
                    print("PASS sustained high RTT switched to faster relay, direct FPS restored", flush=True)
                    screen.click("×", exact=True)
                    screen.wait("custom relay closed", lambda: not relay_active(), timeout=12)
                    screen.click("代理与加速")
                    screen.click("恢复默认配置")
                    screen.see("使用默认配置")
                    run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
                    assert client.wait(timeout=20) == 0
                    local = (client_config / "directdesk" / "DirectDesk_local.toml").read_text()
                    assert re.search(r"""directdesk-low-latency-display\s*=\s*['"]N['"]""", local)
                    legacy = (client_config / "directdesk" / "DirectDesk2.toml").read_text()
                    assert "directdesk-id-directory" not in legacy
                    assert f'{directory}:{authority["port"]}' in legacy
                    assert authority["authority"] in legacy
                    print("PASS custom relay used and previous directory retained on reset", flush=True)
                if id_mode == "ice-nat-recovery":
                    # Blackhole both directions for one second without
                    # tearing down a still-viable direct connection.
                    for side, other in (("host", "client"), ("client", "host")):
                        run(["ip", "netns", "exec", "gw-" + side, "nft", "add", "rule",
                             "ip", "fixture", "direct", "ip", "daddr", nat_lab.GATEWAYS[other], "drop"])
                    time.sleep(1)
                    nat_lab.allow_peer_traffic()
                    run(["xsetroot", "-display", remote_display, "-solid", "#29b53d"])
                    screen.wait("fresh video after jitter",
                                lambda: frame_hits(screen.sample()[1], (41, 181, 61)) > 250, timeout=6)
                    assert screen.find("直连", exact=True)
                    assert 0 <= standby_bytes() - idle <= 256, "brief outage moved media to relay"
                    print("PASS one-second interruption kept the direct route", flush=True)
                    check_display_menu(screen, win, remote_display)
                    check_shared_clipboard(screen, win, remote_display, root)
                    check_file_clipboard(screen, win, remote_display, root)
                    assert screen.find("直连", exact=True)
                    idle = standby_bytes()
                    if nvenc_recovery:
                        screen.wait("NVENC after display and 4:4:4 changes",
                                    lambda: host.call("fixture_encoder")["encoder"].endswith("_nvenc"))
                        refreshes = host.call("fixture_encoder")["intra_refreshes"]
                    from video_bench import animation, recovery_marker
                    painted = stack.enter_context(recovery_marker(win))
                    for side in ("client", "host", "both", "motion"):
                        # Drop one direction, including the next input or feedback packet.
                        def outage():
                            nonlocal started
                            assert frame_hits(screen.sample()[1], (65, 90, 226)) < 250
                            assert not painted(), "marker already visible before the cut"
                            started = time.monotonic()
                            for blocked in (("client", "host") if side in ("both", "motion") else (side,)):
                                other = "client" if blocked == "host" else "host"
                                run(["ip", "netns", "exec", "gw-" + blocked, "nft", "add", "rule",
                                     "ip", "fixture", "direct", "ip", "daddr", nat_lab.GATEWAYS[other], "drop"])

                        def measure_frame():
                            nonlocal elapsed
                            screen.wait("first pixels on restored relay", painted, timeout=6, interval=0.002)
                            first = time.monotonic() - started
                            threshold = 280 if side == "motion" else 250
                            screen.wait("fresh frame on restored relay",
                                        lambda: frame_hits(screen.sample()[1], (65, 90, 226)) > threshold,
                                        timeout=6, interval=0.008)
                            elapsed = time.monotonic() - started
                            print(f"RECOVERY {side} first_ms={first * 1000:.1f} "
                                  f"full_ms={elapsed * 1000:.1f}", flush=True)

                        def repaint():
                            if side != "host":
                                print(f"MEASURE first replayed key {(time.monotonic() - started) * 1000:.1f} ms", flush=True)
                            # While only the viewer's uplink is blocked, the
                            # old downlink could still deliver a fresh frame.
                            # Trigger this repaint after the remote GTK entry
                            # received the replayed Tab, before further editing.
                            run(["xsetroot", "-display", remote_display, "-solid", "#415ae2"])
                            measure_frame()

                        elapsed = None
                        if side == "motion":
                            # Drop both directions during active video without any
                            # input. Only frames captured after the cut have the marker.
                            with animation(640, 480, display=remote_display, hz=60) as mark:
                                time.sleep(0.8)
                                outage()
                                mark()
                                measure_frame()
                        elif side != "host":
                            check_keyboard(screen, win, remote_display, cut=outage, after_tab=repaint)
                        else:
                            outage()
                            repaint()
                        screen.see("中继", exact=True)
                        assert elapsed is not None
                        assert windows() == [win] and not screen.find("输入访问密码")
                        if nvenc_recovery:
                            count = host.call("fixture_encoder")["intra_refreshes"]
                            assert count > refreshes, f"{side} outage rebuilt NVENC or missed the IDR"
                        verify_resumed_relay(idle)
                        nat_lab.allow_peer_traffic()
                        run(["xsetroot", "-display", remote_display, "-solid", "#29b53d"])
                        screen.wait("same desktop returns to direct", switched, timeout=32)
                        idle = standby_bytes()
                        check_pointer("recovered")
                        assert 0 <= standby_bytes() - idle <= 256
                        if nvenc_recovery:
                            stats = host.call("fixture_encoder")
                            assert stats["encoder"].endswith("_nvenc")
                            refreshes = stats["intra_refreshes"]
                            assert refreshes > count, f"{side} direct preview rebuilt NVENC or missed the IDR"
                            print("PASS NVENC recovery keyframes", refreshes, flush=True)
                        print(f"PASS {side} outage, relay video confirmed in {elapsed:.2f}s, "
                              "return to direct without login", flush=True)
                print(f"PASS {id_mode} keeps real video and mouse input in the original guest session", flush=True)
                if id_mode == "ice-nat-recovery":
                    select_smaller_display(screen, win, remote_display)
                    screen.focus_editor(win, "显示")
                    screen.click("×", exact=True)
                    screen.see("输入对方 ID")
                    screen.wait("last viewer restores remote display",
                                lambda: receiver_dimensions(remote_display) == (640, 480), timeout=20)
                    print("PASS last viewer close restores the initial mode", flush=True)
            elif id_mode == "native":
                assert not relay_active(), "a faster relay displaced the signed direct connection"
                assert run(["ss", "-Hnt", "state", "established", "sport", "=", f':{authority["direct"]}']).strip()
                screen.see("直连")
                check_pointer()
                check_controller(screen, win, remote_display)
                check_keyboard(screen, win, remote_display)
                screen.click("首页", exact=True)
                screen.see("输入对方 ID")
                # The second process must hand off the ID and exit, even with
                # an unpaired desktop that has an authenticated session open.
                run([app / "directdesk", "--connect", "123456789"], env=env)
                screen.see("直连", exact=True)
                assert windows() == [win] and not screen.find("输入访问密码")
                check_pointer()
                print("PASS second invocation reused the live ID session", flush=True)
                print("PASS guest ID, delayed native TCP direct beats a ready relay without an overlay", flush=True)
            else:
                assert relay_active()
                screen.see("中继")
                if id_mode == "approval":
                    check_pointer()
                    incoming.click("断开会话")
                    screen.wait("receiver ended the approved session", lambda: not relay_active(), timeout=15)
                    print("PASS local approval, real video, mouse input and receiver disconnect", flush=True)
                else:
                    print("PASS unpaired signed ID, password, one native desktop and no overlay", flush=True)
            if id_mode in ("guest", "ice"):
                pointer = check_cross_screen(screen, win, remote_display, root, host, direct=ice, password_login=password_login)
            if id_mode in LEASE_MODES:
                events = Path("/tmp/session/lease.events")
                expected = ["add"]
                if id_mode in ("ice-nat-pcp", "ice-nat-pmp-lease"):
                    expected = ["lost", "add", "renew"]
                    if id_mode == "ice-nat-pmp-lease":
                        expected.insert(0, "unsupported")
                    wait("short UDP lease renewed", lambda: events.read_text().splitlines() == expected, timeout=20)
                    check_pointer()
                    assert relay_active() and screen.find("直连", exact=True)
                    print("PASS gateway lease renewed on the authenticated route", flush=True)
                assert events.read_text().splitlines() == expected
                if id_mode == "ice-nat-revoke":
                    screen.click("首页", exact=True)
                    screen.click("代理与加速")
                    screen.click(mapping_label)
                else:
                    screen.click("×", exact=True)
                last = "preserved" if id_mode == "ice-nat-owner" else "delete"
                wait("ID mapping cleanup", lambda: events.read_text().splitlines() == expected + [last], timeout=8)
                if id_mode == "ice-nat-revoke":
                    assert windows() == [win]
                    assert screen.find("代理与加速")
                print(f"PASS {id_mode} UDP mapping cleanup ({last})", flush=True)
            host.exit()
            if id_mode in ("guest", "ice"):
                stopped = time.monotonic()
                screen.wait("pointer released on disconnect", lambda: pointer()[0] > 1170, timeout=5)
                print(f"PASS {id_mode} receiver stopped, pointer returned in "
                      f"{time.monotonic() - stopped:.2f}s", flush=True)
            if nat:
                assert not (host.dir / "node").exists()
            else:
                release_check(hostfd)
            return
        screen.click("配对与网络")
        run(["xdotool", "windowactivate", "--sync", win])
        screen.focus_editor(win, "粘贴配对码")
        # The input never occurs in argv or the test log.
        run(
            ["xdotool", "type", "--clearmodifiers", "--delay", "1", "--file", "-"],
            input=invite.encode(),
        )
        # Key events are asynchronous. Wait for the protected editor to
        # consume the entire invite before activating the join action.
        def invite_entered():
            field = screen.find("粘贴配对码")
            return field and field.queryText().characterCount == len(invite)

        screen.wait("pairing input received", invite_entered, timeout=12)
        screen.click("加入网络", exact=True)
        screen.see("已加入私有网络")
        screen.click("配对与网络", exact=True)
        screen.see("退出并切换网络")
        profile = screen.wait(
            "GUI profile",
            lambda: next(client_config.rglob(("DirectDesk-Service" if managed else "DirectDesk") + "/config.toml"), None),
        )
        pidfile = root / "client.pid"
        screen.wait("GUI sidecar", pidfile.is_file)
        clientfd = os.pidfd_open(int(pidfile.read_text()))
        stack.callback(os.close, clientfd)
        if managed and not id_mode:
            pid = int(pidfile.read_text())
            run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
            assert client.wait(timeout=20) == 0
            assert service.poll() is None and not select.select([clientfd], [], [], 0)[0]
            # Reopening the real native runner must attach to the same profile and child.
            client = background(stack, [app / "directdesk"], env)
            screen = Screen(client)
            screen.see("私网在线")
            check_activation_bus(client)
            screen.click("配对与网络")
            screen.see("退出并切换网络")
            assert int(pidfile.read_text()) == pid
            win = screen.wait("reopened window", lambda: next(iter(windows()), None))
            run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
            assert client.wait(timeout=20) == 0
            assert not select.select([clientfd], [], [], 0)[0]
            service.terminate()
            assert service.wait(timeout=30) == 0
            release_check(clientfd)
            assert not (profile.parent / "control.json").exists()
            host.exit()
            release_check(hostfd)
            print("PASS release Rust GUI attaches to native service, closes, reattaches to the same Sidecar, and explicit service stop reaps it", flush=True)
            return
        screen.click("显示二维码")
        screen.see("二维码包含入网凭据")
        screen.click("复制配对码")

        def clipboard():
            return subprocess.run(
                ["xclip", "-selection", "clipboard", "-o"],
                capture_output=True,
                timeout=3,
            ).stdout

        assert clipboard().strip() == invite.encode()
        copied_at = time.monotonic()
        print("PASS unpaired release UI, join, QR and sensitive clipboard", flush=True)

        hardware = "DIRECTDESK_LAB_REQUIRE_HW" in os.environ
        rpc = (root / "client.pid.rpc").read_text().strip()
        assert rpc.startswith("127.0.0.1:")
        node_id = re.search(r'^node_id = "([a-f0-9-]+)"', profile.read_text(), re.M)[1]

        def desktop_ports():
            rules = json.loads(run([bins / "easytier-cli", "-p", rpc, "-i", node_id,
                                    "-o", "json", "port-forward", "list"]))["cfgs"]
            assert any(r["bind_addr"]["port"] == 0 and r["bind_addr"] == r["dst_addr"] for r in rules)
            return {r["bind_addr"]["port"] for r in rules if r["dst_addr"]["port"] == 21128}

        late = id_mode in ("late", "slow", "congested", "interrupted")
        slow = threading.Event()
        use_udp = hardware or late or outage
        blocked = threading.Event()

        def add_private_path():
            if use_udp:
                endpoint = wait("IPv4 UDP listener", lambda: host.udp_endpoint(bins))
                if outage:
                    endpoint = stack.enter_context(udp_link(
                        endpoint, delay_seconds=lambda: None if blocked.is_set() else 0.035
                    ))
                if id_mode in ("slow", "congested"):
                    if id_mode == "slow":
                        slow.set()
                    delay = 0.060 if id_mode == "slow" else 0.55
                    endpoint = stack.enter_context(udp_link(endpoint, delay_seconds=lambda: delay if slow.is_set() else 0))
                run([bins / "easytier-cli", "-p", rpc, "-i", node_id, "connector", "add", endpoint])
                if outage:
                    wait("private UDP path established", lambda: any(
                        peer["id"] == node_id and peer.get("carrier") == "udp" for peer in host.peers()
                    ))
                else:
                    wait("private UDP path established", lambda: host.udp_p2p(bins))
            else:
                tcp = re.search(r'"tcp://0\.0\.0\.0:(\d+)"', profile.read_text())[1]
                host.cli(bins, "connector", "add", f"tcp://127.0.0.1:{tcp}")

        screen.click("远程控制", exact=True)
        expected_carrier = "udp" if use_udp else "tcp"
        path_label = "局域网 · " + expected_carrier.upper()
        if not late:
            if outage:
                wait("standby relay path", lambda: any(
                    peer["id"] == node_id and peer["link"] == "relay" for peer in host.peers()
                ))
            add_private_path()
            screen.see(path_label)
        if id_mode in ("paired", "trusted"):
            screen.click("安全与访问")
            screen.click("复制公钥")
            screen.click("远程控制", exact=True)
            key = clipboard().strip().decode()
            assert re.fullmatch(r"[A-Za-z0-9_-]{43}", key)
            if managed and id_mode == "paired":
                # A busy endpoint must fail closed, including on the service path.
                try:
                    host.call("set_trust_mode", enabled=True)
                except ValueError as error:
                    assert str(error) == "set_trust_mode"
                    assert not host.call("trust_status")["enabled"]
                else:
                    raise AssertionError("accepted trust mode with an occupied metadata port")
                print("PASS occupied metadata port kept trusted access disabled", flush=True)
            metadata_port.close()
            host.call("set_trust_mode", enabled=True)
            assert host.call("trust_status")["enabled"]
            host.call("trust_device", peer=node_id, public_key=key)
            if id_mode == "paired":
                host.call("revoke_trust", peer=node_id)
        if id_mode:
            connect_id()
        else:
            # The outage fixture also shows a relay card. Its order depends
            # on discovery and it intentionally rejects remote control.
            if outage:
                screen.see("远程桌面 · FixtureRelay", exact=True)
            screen.click("远程桌面 · FixtureReceiver", exact=True)
            # Legacy card sessions keep the native first-use warning.
            screen.see("连接身份未验证")
            screen.click("继续连接")
        if managed and id_mode == "paired":
            screen.see("在这台设备上记住密码", exact=True)
            assert not relay_active()
            previous_ports = desktop_ports()
            assert len(previous_ports) == 1
            screen.click("×", exact=True)
            screen.wait("cancelled login releases its desktop", lambda: not desktop_ports(), timeout=10)
            screen.see("输入对方 ID")
            connect_id()
            screen.see("在这台设备上记住密码", exact=True)
            assert desktop_ports() == previous_ports
            print("PASS cancelled login releases the private socket and reconnects on the same port", flush=True)
        if id_mode != "trusted":
            password_login()

        def frame(color):
            if screen.find("密码错误"):
                raise RuntimeError("fixture password rejected")
            _, colors = screen.sample()
            return frame_hits(colors, color) > 250

        screen.wait("first remote frame on client", lambda: frame(FRAME_COLORS[0]), timeout=90)
        if late:
            assert relay_active() and not desktop_ports()
            screen.see("中继")
            screen.see("等待私网直连")
            if id_mode in ("interrupted", "congested"):
                display.call("fixture_hold_preview", enabled=True)
            print("PASS native relay delivered a real frame before UDP was available", flush=True)
            add_private_path()
            if slow.is_set():
                screen.wait("slow UDP candidate opened", desktop_ports, timeout=25)
                def rejected():
                    assert relay_active(), "slow candidate displaced the ID relay"
                    return screen.find("直连延迟较高")

                screen.wait("measured delay rejection with relay intact", rejected, timeout=30)
                screen.see("直连试测")
                screen.wait("rejected UDP forward released", lambda: not desktop_ports(), timeout=20)
                assert relay_active() and frame(FRAME_COLORS[0])
                print("PASS slow UDP trial retired while original relay continued", flush=True)
                slow.clear()
            if id_mode == "congested":
                screen.see("验证直连画面")
                slow.set()
                display.call("fixture_hold_preview", enabled=False)
                screen.see("画面传输较慢")
                screen.see("试帧往返")
                screen.wait("congested forward released", lambda: not desktop_ports(), timeout=10)
                assert relay_active() and frame(FRAME_COLORS[0])
                slow.clear()
                print("PASS fast echo then delayed video rejected on the live relay", flush=True)
            if id_mode == "interrupted":
                screen.see("验证直连画面")
                assert relay_active() and desktop_ports()
                run(["xsetroot", "-display", remote_display, "-solid", "#4168e2"])
                screen.wait("fresh frame during stalled preview", lambda: frame((65, 104, 226)), timeout=10)
                check_pointer()
                screen.wait("expired preview reported", lambda:
                            screen.find("直连试帧超时") or screen.find("直连验证中断"))
                assert relay_active() and not screen.find("直连延迟较高")
                screen.wait("timed-out forward released", lambda: not desktop_ports(), timeout=10)
                print("PASS missing keyframe keeps new video on relay and releases candidate", flush=True)
                screen.see("验证直连画面")
                host.call("set_controlled", enabled=False)
                display.call("fixture_hold_preview", enabled=False)
                screen.see("直连验证中断")
                screen.wait("revoked forward released", lambda: not desktop_ports(), timeout=10)
                assert relay_active() and frame((65, 104, 226))
                print("PASS revocation during preview prevented the switch", flush=True)
                host.call("set_controlled", enabled=True)
            started = time.monotonic()

            def promoted():
                assert not screen.find("在这台设备上记住密码", exact=True), "second login after switch"
                if not relay_active():
                    return len(desktop_ports()) == 1
                run(["xsetroot", "-display", remote_display, "-solid", "#cc269c"])
                return False

            screen.wait("authenticated live relay to UDP handoff", promoted, timeout=35)
            assert host.udp_p2p(bins)
            print(f"PASS relay retired after private UDP keyframe in {time.monotonic() - started:.2f}s", flush=True)
        # A single change during the first keyframe can leave Xvfb idle before
        # capture starts reporting damage. Keep the receiver changing while
        # checking the same second color and coverage on the client.
        shades = cycle(("#26c888", "#32c890", "#16ba88"))
        next_update = 0.0

        def second_frame():
            nonlocal next_update
            if frame(FRAME_COLORS[1]):
                return True
            if time.monotonic() >= next_update:
                run(["xsetroot", "-display", remote_display, "-solid", next(shades)])
                next_update = time.monotonic() + 0.5
            return False

        if outage:
            previous_ports = desktop_ports()
            assert len(previous_ports) == 1
            assert not frame(FRAME_COLORS[1])
            started = time.monotonic()
            blocked.set()
        screen.wait("second remote frame on client", second_frame, timeout=8 if outage else 90)
        if outage:
            elapsed = round((time.monotonic() - started) * 1000)
            print(f"MEASURE unmodified release window recovered after UDP loss in {elapsed} ms", flush=True)
            assert elapsed <= 2000, "no new pixels in the original desktop within 2s"
            assert desktop_ports() == previous_ports
            check_pointer()
            assert not screen.find("在这台设备上记住密码")
            blocked.clear()
            run(["xsetroot", "-display", remote_display, "-solid", "#4168e2"])
            screen.wait("third desktop frame", lambda: frame((65, 104, 226)), timeout=10)
            print("PASS original desktop kept video, pointer and port during UDP loss", flush=True)
        assert windows() == [win], "native session opened an extra window"
        if id_mode in ("fallback", "forced"):
            if id_mode == "fallback":
                assert (root / "client.pid.blocked").is_file()
            assert relay_active() and not screen.find("隧道延迟")
            assert not desktop_ports()
            screen.see("中继")
            print(f"PASS {id_mode} retains signed native relay and password login", flush=True)
        elif late:
            assert not relay_active() and len(desktop_ports()) == 1
            check_pointer()
            print("PASS video and pointer input on original desktop after relay retirement", flush=True)
        elif id_mode:
            screen.wait("ID relay retired before desktop frames", lambda: not relay_active(), timeout=5)
            print("PASS signed ID relay replaced with authenticated private direct connection", flush=True)
        if not managed and id_mode not in ("fallback", "forced"):
            for label in ("FPS", "隧道延迟", "丢包", path_label):
                screen.see(label)
            if hardware:
                codec = screen.wait(
                    "negotiated H.264 or H.265",
                    screen.hardware_codec,
                    timeout=20,
                )
                assert host.udp_p2p(bins), "UDP P2P route lost during rendering"
                print("PASS release client displayed UDP P2P frames using", codec, flush=True)
                if video:
                    from video_bench import window_rates
                    window_rates(screen, remote_display, video)
                    assert host.udp_p2p(bins) and windows() == [win]
            if late:
                assert not any(screen.find(label) for label in ("等待私网直连", "直连延迟较高", "画面传输较慢", "验证直连画面", "稍后重试直连"))
            print("PASS native quality monitor and live DirectLink metrics", flush=True)
        print(
            f"PASS {id_mode or 'card'} authentication and two captured frames in the original window",
            flush=True,
        )

        screen.click("首页", exact=True)
        if hardware and video:
            # Close the window while a hidden tab still owns a hardware decoder.
            # Closing the tab or leaving the network first masks driver teardown races.
            screen.see("输入对方 ID")
            assert host.udp_p2p(bins) and windows() == [win]
            elapsed = close_video_window(client, win)
            release_check(clientfd)
            host.exit()
            release_check(hostfd)
            print(f"PASS active hardware decoder window exit in {elapsed:.2f}s, both sidecars reaped", flush=True)
            return
        if id_mode in ("paired", "trusted") or late:
            ports = desktop_ports()
            assert len(ports) == 1
            for reopen in (connect_id, lambda: screen.click("远程桌面 · FixtureReceiver", exact=True)):
                reopen()
                screen.wait("same desktop from ID or card", lambda: frame(FRAME_COLORS[1]), timeout=15)
                assert not screen.find("连接身份未验证"), "reopening a verified session asked for approval"
                assert windows() == [win], "reopening a session changed the set of visible windows"
                assert not relay_active() and desktop_ports() == ports
                screen.click("首页", exact=True)
            print("PASS repeated ID and card share one private desktop and stable forward", flush=True)
        if managed:
            assert agent.poll() is None and service.poll() is None
            if id_mode == "paired":
                # Kill only the private child we just launched. No GUI cleanup
                # hook should be needed for the IPC lease to expire.
                client.kill()
                assert client.wait(timeout=20) == -signal.SIGKILL
            else:
                run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
                assert client.wait(timeout=20) == 0
            wait("desktop forward released after GUI exit", lambda: not desktop_ports(), timeout=10)
            assert service.poll() is None and not select.select([clientfd], [], [], 0)[0]
            service.terminate()
            assert service.wait(timeout=30) == 0
            release_check(clientfd)
            display.exit()
            host.exit()
            release_check(hostfd)
            print("PASS signed ID across two service owners, GUI exit releases the desktop forward and keeps the tunnel", flush=True)
            return
        screen.click("代理与加速")
        screen.see("控制器 HTTP")
        screen.click("应用信令设置")
        screen.see("确认应用")
        screen.click("取消", exact=True)
        screen.click("网络诊断")
        screen.click("开始体检")
        screen.see("代理节点命中 · 1")
        screen.see("TUN DIRECT 直出 · 1")
        payload = parse_qs(urlparse(invite).query)["d"][0]
        secret = json.loads(base64.urlsafe_b64decode(payload + "==="))["network_secret"]
        for label, ext in [("导出脱敏报告 · Markdown", "md"), ("导出脱敏报告 · JSON", "json")]:
            screen.click(label)
            # Set a destination in the sandbox via the GTK save dialog.
            screen.wait("native save dialog", lambda: len(windows()) > 1, timeout=12)
            run(["xdotool", "sleep", "0.3", "key", "ctrl+l", "sleep", "0.2", "key", "ctrl+a"])
            run(["xdotool", "type", "--delay", "20", str(downloads / f"DirectDesk-diagnostics-ui.{ext}")])
            run(["xdotool", "key", "Return"])
            output = screen.wait(
                f"new sanitized {ext} report",
                lambda: next(downloads.glob(f"DirectDesk-diagnostics-*.{ext}"), None),
            )
            body = output.read_text()
            assert all(
                v not in body
                for v in (
                    secret,
                    invite,
                    "ui-private-lab",
                    "FixtureReceiver",
                    str(root),
                    "192.0.2.0",
                )
            )
            if ext == "json":
                report = json.loads(body)
                assert report["proxy"]["outbounds"] == {
                    "direct": 1,
                    "proxied": 1,
                    "unknown": 0,
                }
                assert any(node["link"] == "lan" and node.get("carrier") == expected_carrier
                           for node in report["tunnel"])
            else:
                assert f"| lan | {expected_carrier} |" in body
        screen.wait(
            "30-second clipboard expiry",
            lambda: time.monotonic() >= copied_at + 30
            and clipboard() != invite.encode(),
            timeout=33,
        )
        print(
            "PASS controller and four layers, both redacted exports and clipboard expiry",
            flush=True,
        )
        screen.click("配对与网络")
        screen.click("退出并切换网络")
        screen.click("确认退出", exact=True)
        screen.see("创建私有网络")
        release_check(clientfd)
        assert not profile.exists()
        assert not (profile.parent / "control.json").exists()
        # A new network on the same window must also relinquish a running sidecar at exit.
        pidfile.unlink()
        screen.focus_editor(win, "输入网络名称")
        run(["xdotool", "type", "switched-fixture"])
        screen.click("创建网络", exact=True)
        screen.see("退出并切换网络")
        screen.wait("new network sidecar", pidfile.is_file)
        newfd = os.pidfd_open(int(pidfile.read_text()))
        stack.callback(os.close, newfd)
        run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
        code = client.wait(timeout=20)
        if code != 0:
            raise RuntimeError(f"release runner exit status {code}")
        release_check(newfd)
        assert not (profile.parent / "control.json").exists()
        host.exit()
        release_check(hostfd)
        if outage:
            relay.exit()
            release_check(relayfd)
        print(
            "PASS confirmed leave, second network, normal GUI exit and all owned sidecars reaped",
            flush=True,
        )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("test_binary", type=Path)
    p.add_argument("bundle", type=Path)
    p.add_argument("--isolated", action="store_true")
    p.add_argument("--id-mode", choices=["guest", "native", "approval", *ICE_MODES, "paired", "trusted", "fallback", "forced", "late", "slow", "congested", "interrupted"], help="use a signed isolated ID service")
    p.add_argument("--nvidia", action="store_true", help="verify rendered H.264/H.265 over UDP P2P on an NVIDIA workstation")
    p.add_argument("--service", action="store_true", help="use a service-owned tunnel and an attached desktop")
    p.add_argument("--outage", action="store_true", help="cut paired UDP and verify visible relay recovery")
    p.add_argument("--video", choices=["1920x1080", "2560x1440", "3840x2160"],
                   help="measure NVIDIA FPS or input-to-visible latency with --id-mode ice-nat-quality")
    p.add_argument("--vaapi", action="store_true", help="use the local render node for the video interaction test")
    p.add_argument("--gpu-viewer", action="store_true",
                   help="require NVIDIA GL interop on a private Sway/Xwayland display")
    p.add_argument("--video-fullscreen", action="store_true",
                   help="measure X11 window updates and input at the sender's full resolution")
    p.add_argument("--video-seconds", type=int, help="seconds to measure per quality level (6–300)")
    p.add_argument("--video-fps", type=int, choices=(60, 90, 120), help="exercise this requested frame rate")
    p.add_argument("--video-rtt-ms", type=int, help="simulated direct round trip in ms for ice-nat-quality video (default 40)")
    p.add_argument("--relay-delay-ms", type=int, default=0,
                   help="one-way latency for the isolated ID relay with an ICE desktop")
    args = p.parse_args()
    if not 0 <= args.relay_delay_ms <= 1000 or (args.relay_delay_ms and args.id_mode not in ICE_MODES):
        p.error("--relay-delay-ms requires an ICE desktop and a value from 0 to 1000")
    if (args.video_rtt_ms is not None or args.video_seconds is not None or args.video_fps
            or args.vaapi or args.video_fullscreen):
        if not args.video or args.id_mode != "ice-nat-quality":
            p.error("video benchmark options require --video --id-mode ice-nat-quality")
        if args.video_seconds is not None and not 6 <= args.video_seconds <= 300:
            p.error("--video-seconds must be between 6 and 300")
        if args.video_rtt_ms is not None and not 1 <= args.video_rtt_ms <= 1000:
            p.error("--video-rtt-ms must be between 1 and 1000")
        if args.vaapi and args.nvidia:
            p.error("select a single GPU backend")
    if args.gpu_viewer and (not args.video_fullscreen or args.vaapi):
        p.error("--gpu-viewer requires --video-fullscreen with NVIDIA")
    if args.video:
        if args.id_mode not in (None, "ice-nat-quality"):
            p.error("--video requires the device card or ice-nat-quality")
        if args.id_mode and args.relay_delay_ms < 50:
            p.error("use --relay-delay-ms 50 or higher with --video --id-mode ice-nat-quality")
        args.nvidia = not args.vaapi
    if args.outage and (args.id_mode or args.service or args.video or args.nvidia):
        p.error("--outage runs a standalone three-node scenario")
    if args.nvidia and args.id_mode not in (None, "late", "ice-nat-quality", "ice-nat-recovery"):
        p.error("--nvidia supports device card, late, ice-nat-quality and ice-nat-recovery tests")
    if args.service and (args.nvidia or args.id_mode not in (None, "paired", "trusted", "late")):
        p.error("--service supports standalone attachment or the paired, trusted and late ID modes")
    binary, bundle = args.test_binary.resolve(strict=True), args.bundle.resolve(
        strict=True
    )
    if args.isolated:
        private(binary, bundle, args.service, args.id_mode, args.outage, args.video,
                args.relay_delay_ms, args.video_rtt_ms or 40, args.video_fps or 60, args.video_fullscreen,
                args.video_seconds or 6)
        return
    cmd = [
        "bwrap",
        "--die-with-parent",
        "--unshare-all",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/run",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/tmp/session",
        "--chdir",
        "/tmp/session",
        "--clearenv",
        "--setenv",
        "HOME",
        "/tmp/session",
        "--setenv",
        "XDG_RUNTIME_DIR",
        "/tmp/session",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "PATH",
        "/usr/sbin:/usr/bin:/sbin:/bin",
        "--setenv",
        "TOKIO_WORKER_THREADS",
        "2",
    ]
    if args.id_mode in CLICK_MODES:
        # Create the mount point inside a private /etc, including on fresh
        # runners without a system DirectDesk installation.
        cmd += ["--tmpfs", "/etc"]
        for name in ("alternatives", "dbus-1", "fonts", "ld.so.cache", "machine-id",
                     "nsswitch.conf", "passwd", "group", "hosts", "X11"):
            cmd += ["--ro-bind-try", f"/etc/{name}", f"/etc/{name}"]
        cmd += ["--tmpfs", "/etc/directdesk"]
    if args.id_mode in ("guest", "approval", *CLICK_MODES):
        # The connection manager serves both consent and file operations.
        # Give its loginctl lookup an active seat only inside this namespace.
        cmd += ["--ro-bind", str(HERE.parent / "fixtures/loginctl"), "/usr/bin/loginctl"]
    if args.id_mode in ICE_MODES:
        cmd += ["--setenv", "DIRECTDESK_LAB_PARENT_NET", str(os.stat("/proc/self/ns/net").st_ino)]
        if not args.gpu_viewer:
            cmd += ["--unshare-user", "--uid", "0", "--gid", "0", "--cap-add", "CAP_NET_ADMIN"]
            if args.id_mode in NAT_MODES:
                cmd += ["--cap-add", "CAP_SYS_ADMIN"]
    if args.id_mode == "ice-nat-clock":
        # Multiple SCTP, ICE and video threads reload the same timestamp file.
        # Serialize reloads to avoid briefly seeing the unadjusted wall clock.
        library = Path(os.environ.get("DIRECTDESK_LAB_FAKETIME", "/usr/lib/x86_64-linux-gnu/faketime/libfaketimeMT.so.1"))
        if not library.is_file():
            p.error("ice-nat-clock requires libfaketime or DIRECTDESK_LAB_FAKETIME")
        cmd += ["--ro-bind", str(library.resolve()), "/tmp/fixture-clock.so"]
    if args.vaapi:
        node = "/dev/dri/renderD128"
        cmd += ["--dev-bind", node, node, "--setenv", "DIRECTDESK_LAB_REQUIRE_HW", "1"]
    elif args.nvidia:
        enable_nvidia(cmd)
    if args.service:
        cmd += ["--uid", "0", "--gid", "0", "--tmpfs", "/usr/local"]
    if os.environ.get("LD_LIBRARY_PATH"):
        cmd += ["--setenv", "LD_LIBRARY_PATH", os.environ["LD_LIBRARY_PATH"]]
    if args.id_mode not in NAT_MODES:
        cmd += ["dbus-run-session", "--"]
    if args.gpu_viewer:
        sway = shutil.which("sway")
        if not sway or not shutil.which("Xwayland"):
            p.error("--gpu-viewer requires sway and Xwayland")
        node = "/dev/dri/renderD128"
        cmd += ["--dev-bind", node, node, "--setenv", "DIRECTDESK_LAB_GPU_VIEWER", "1",
                "/usr/bin/python3", str(HERE.with_name("gpu_viewer.py")), sway, args.video]
    else:
        cmd += ["xvfb-run", "-a", "-s",
                f"-screen 0 {args.video if args.video_fullscreen else '1200x900'}x24 -nolisten tcp"]
    subprocess.run(
        cmd
        + [
            "/usr/bin/python3",
            str(HERE),
            str(binary),
            str(bundle),
            "--isolated",
        ] + (["--service"] if args.service else []) + (["--outage"] if args.outage else [])
        + (["--id-mode", args.id_mode] if args.id_mode else [])
        + (["--relay-delay-ms", str(args.relay_delay_ms)] if args.relay_delay_ms else [])
        + (["--video", args.video] if args.video else [])
        + (["--video-fullscreen"] if args.video_fullscreen else [])
        + (["--video-seconds", str(args.video_seconds)] if args.video_seconds else [])
        + (["--video-fps", str(args.video_fps)] if args.video_fps else [])
        + (["--video-rtt-ms", str(args.video_rtt_ms)] if args.video_rtt_ms else []),
        check=True,
    )


if __name__ == "__main__":
    main()
