"""Two clean GUI logins, no overlay or ID server, on an isolated Ethernet segment."""
import argparse
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import re
import resource
import secrets
import select
import shlex
import socket
import subprocess
import sys
import time

from desktop_e2e import wait_drag_ready, DRAG_SOURCE, Screen, activate_accessibility, background, run, wait

HERE = Path(__file__).resolve()
SIDES = ("desk", "screen")
WIDTH, HEIGHT = 1100, 780


def isolated():
    parent = os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    if not parent or str(os.stat("/proc/self/ns/net").st_ino) == parent:
        raise RuntimeError("private network namespace required")
    os.umask(0o077)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def own_desktop(bundle, name):
    isolated()
    if set(dict(socket.if_nameindex()).values()) != {"lo", "eth0"}:
        raise RuntimeError("unexpected lab network")
    # ip netns exec creates a private mount namespace. Neither GUI can see
    # the other login's IPC sockets, keyring, configuration or X11 server.
    if str(os.stat("/proc/self/ns/mnt").st_ino) == os.environ["LAN_LAB_MOUNT"]:
        raise RuntimeError("private mount namespace required")
    run(["mount", "--make-rprivate", "/"])
    run(["mount", "-t", "tmpfs", "tmpfs", "/tmp"])
    home = Path("/tmp/desktop")
    home.mkdir()
    if name == "desk":
        # A home-directory placeholder must not block creation of LanScreen.
        (home / ".git").mkdir()
    env = dict(os.environ, HOME=str(home), XDG_RUNTIME_DIR=str(home),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_DATA_HOME=str(home / ".local/share"),
               XDG_SESSION_TYPE="x11", GDK_BACKEND="x11", LIBGL_ALWAYS_SOFTWARE="1",
               GTK_MODULES="atk-bridge")
    os.chdir(home)
    args = ["dbus-run-session", "--", "xvfb-run", "-a", "-s",
            f"-screen 0 {WIDTH}x{HEIGHT}x24 -nolisten tcp", sys.executable,
            str(HERE), str(bundle), "--desktop", name]
    os.execvpe(args[0], args, env)


def pointer(control=False):
    import ctypes as c
    x = c.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    assert display.value
    try:
        x.XDefaultRootWindow.restype = c.c_ulong
        root = c.c_ulong(x.XDefaultRootWindow(display))
        a, b = c.c_ulong(), c.c_ulong()
        coords = [c.c_int() for _ in range(4)]
        mask = c.c_uint()
        assert x.XQueryPointer(display, root, c.byref(a), c.byref(b),
                               *(c.byref(i) for i in coords), c.byref(mask))
        if control:
            return bool(mask.value & (1 << 2))
        return [coords[0].value, coords[1].value, bool(mask.value & (1 << 8))]
    finally:
        x.XCloseDisplay(display)


def edge_drop(screen, root, win, case):
    """Send a real XDND drag to the edge while the main window is minimized."""
    sources = []
    size = (24 if case == "stream" else 2) * 1024 * 1024 + 31
    for index, length in enumerate((size, 4097, 0)):
        source = root / f"传输 {case}-{index} #100%.bin"
        source.write_bytes(secrets.token_bytes(length))
        sources.append(source)

    def target_visible():
        return subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", "^DirectDesk Drop$"],
            capture_output=True, timeout=2).returncode == 0

    run(["xdotool", "windowminimize", "--sync", win])
    time.sleep(.35)
    with contextlib.ExitStack() as stack:
        background(stack, [sys.executable, "-c", DRAG_SOURCE, *(p.as_uri() for p in sources)])
        window = run(["xdotool", "search", "--sync", "--onlyvisible", "--name",
                      "^DirectDeskDragSource$"]).decode().strip()
        run(["xdotool", "mousemove", "--window", window, "33", "35", "sleep", ".2", "mousedown", "1"])
        try:
            for x in (112, 181, 326, 630, WIDTH - 1):
                time.sleep(.19)
                run(["xdotool", "mousemove", str(x), "450"])
            screen.wait("LAN edge drop target", target_visible, timeout=8)
            wait_drag_ready(screen)
        finally:
            run(["xdotool", "mouseup", "1"])
        screen.wait("LAN transfer review", lambda: screen.find("确认发送"), timeout=9)
        assert not target_visible()
    return digests(sources)


def digests(paths):
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}


def selection(kind):
    """Read only a synthetic selection inside this login's private X server."""
    from PIL import Image
    from urllib.parse import unquote, urlsplit
    mime = {"text": "UTF8_STRING", "image": "image/png", "files": "text/uri-list"}[kind]
    try:
        data = run(["xclip", "-selection", "clipboard", "-out", "-target", mime])
    except subprocess.CalledProcessError:
        return False
    if kind == "files":
        paths = []
        for line in data.decode().splitlines():
            if not line or line.startswith("#"):
                continue
            uri = urlsplit(line)
            assert uri.scheme == "file" and not uri.netloc
            path = Path(unquote(uri.path))
            assert path.parent.name.startswith("DirectDesk-paste-")
            assert path.parent.stat().st_mode & 0o077 == 0
            paths.append(path)
        return digests(paths)
    if kind == "image":
        if not data.startswith(b"\x89PNG\r\n\x1a\n"):
            return False
        data = Image.open(io.BytesIO(data)).convert("RGBA").tobytes()
    return hashlib.sha256(data).hexdigest()


def copy_selection(stack, kind):
    from PIL import Image
    if kind in ("image", "uhd"):
        size = (3840, 2160) if kind == "uhd" else (320, 190)
        pixels = secrets.token_bytes(size[0] * size[1] * 4)
        output = io.BytesIO()
        Image.frombytes("RGBA", size, pixels).save(output, "PNG")
        mime, data = "image/png", output.getvalue()
        expected = hashlib.sha256(pixels).hexdigest()
    elif kind == "files":
        paths = []
        for index, size in enumerate((0, 1024 * 128 + 7)):
            path = Path.home() / f"剪贴板 {index} #100%.bin"
            path.write_bytes(secrets.token_bytes(size))
            paths.append(path)
        mime = "text/uri-list"
        data = "".join(p.as_uri() + "\r\n" for p in paths).encode()
        expected = digests(paths)
    else:
        mime = "UTF8_STRING"
        prefix = "directlink://join?" if kind == "invite" else "跨屏\n✓ "
        data = (prefix + secrets.token_hex(20)).encode()
        expected = hashlib.sha256(data).hexdigest()
    source = Path.home() / "test-selection"
    source.write_bytes(data)
    background(stack, ["xclip", "-quiet", "-selection", "clipboard", "-target", mime, str(source)])
    wait("local X11 copy", lambda: subprocess.run(
        ["xclip", "-out", "-selection", "clipboard", "-target", mime],
        capture_output=True, timeout=3).stdout == data, 5)
    return expected


# Only a digest of synthetic test input leaves this isolated GTK widget.
EDITOR = """
import gi, hashlib
from pathlib import Path
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk
window = Gtk.Window(title="DirectDesk keyboard test")
window.set_default_size(450, 180)
editor = Gtk.TextView()
def changed(buf):
    value = buf.get_text(*buf.get_bounds(), True)
    (Path.home() / "text.digest").write_text(hashlib.sha256(value.encode()).hexdigest())
buf = editor.get_buffer()
buf.connect("changed", changed)
changed(buf)
window.add(editor)
window.show_all()
editor.grab_focus()
Gtk.main()
"""


def keyboard_test(desk, other, enter, ready, ip):
    def check(node, value):
        digest = hashlib.sha256(value.encode()).hexdigest()
        wait("GTK text digest", lambda: node("typed") == digest, 5)

    def back():
        desk("mouse", "mousemove_relative", "--", -95, 0)
        wait("keyboard follows seam", lambda: desk("pointer")[0] > WIDTH - 50, 5)

    for node in (desk, other):
        node("see", "键盘跟随鼠标")
        node("editor")
    desk("click", "键盘跟随鼠标", True)
    desk("click", "取消", True)
    desk("click", "键盘跟随鼠标", True)
    desk("click", "允许键盘控制", True)
    desk("see", "等待对方允许键盘控制")
    desk("focus")
    enter()
    desk("mouse", "key", "a")
    check(desk, "a")
    check(other, "")
    back()
    other("click", "键盘跟随鼠标", True)
    other("click", "允许键盘控制", True)
    for node in (desk, other):
        node("see", "键鼠已联动")
        node("focus")
    enter()
    desk("mouse", "key", "--delay", 40, "shift+d", "x", "BackSpace", "1", "Left", "d", "End", "Return")
    check(other, "Dd1\n")
    check(desk, "a")
    desk("mouse", "key", "--delay", 45, "ctrl+a", "ctrl+c", "Right", "ctrl+v")
    check(other, "Dd1\nDd1\n")
    back()
    desk("mouse", "key", "b")
    check(desk, "ab")
    check(other, "Dd1\nDd1\n")
    print("Mutual keyboard consent, GTK shortcuts, seam return and local isolation passed", flush=True)
    # Copy locally, cross the seam and paste using the same physical keyboard.
    for node in (desk, other):
        node("click", "共享剪贴板", True)
        node("click", "允许共享剪贴板")
    for node in (desk, other):
        node("see", "剪贴板已共享")
        node("focus")
    desk("mouse", "key", "--delay", 45, "ctrl+a", "ctrl+c")
    wait("new selection reached peer", lambda: other("paste", "text") == desk("typed"), 6)
    enter()
    desk("mouse", "key", "--delay", 45, "ctrl+a", "ctrl+v")
    check(other, "ab")
    desk("mouse", "key", "--delay", 45, "z", "ctrl+a", "ctrl+c")
    wait("peer selection reached controller", lambda: desk("paste", "text") == other("typed"), 6)
    back()
    desk("mouse", "key", "--delay", 45, "ctrl+v")
    check(desk, "abz")
    for node in (desk, other):
        node("click", "共享剪贴板", True)
    print("Crossing with real GTK copy and paste in both directions passed", flush=True)
    for action in ("escape", "offline", "revoke"):
        enter()
        desk("mouse", "keydown", "Control_L")
        wait("receiver holds Ctrl", lambda: other("ctrl"), 3)
        if action == "offline":
            ip("-n", "screen", "link", "set", "eth0", "down")
        elif action == "revoke":
            other("click", "键盘跟随鼠标", True)
        else:
            desk("mouse", "key", "Escape")
        wait("receiver releases Ctrl", lambda: not other("ctrl"), 5)
        wait("local keyboard restored", lambda: desk("pointer")[0] > WIDTH - 50, 5)
        desk("mouse", "keyup", "Control_L")
        if action == "offline":
            ip("-n", "screen", "link", "set", "eth0", "up")
            ready()
            for node in (desk, other):
                node("see", "键鼠已联动")
        if action == "revoke":
            desk("see", "等待对方允许键盘控制")
    enter()
    desk("mouse", "key", "c")
    check(desk, "abzc")
    back()
    for node in (desk, other):
        node("close_editor")
    desk("click", "键盘跟随鼠标", True)
    print("Held Ctrl released on Esc, link loss, reconnect and consent revocation", flush=True)


def clipboard_test(desk, other):
    for node in (desk, other):
        node("see", "两端开启后")
    original = other("copy", "text")
    desk("click", "共享剪贴板", True)
    desk("click", "取消", True)
    desk("see", "两端开启后")
    desk("click", "共享剪贴板", True)
    desk("click", "允许共享剪贴板")
    desk("see", "等待对方开启")
    before = desk("copy", "text")
    other("click", "共享剪贴板", True)
    other("click", "允许共享剪贴板")
    for node in (desk, other):
        node("see", "剪贴板已共享")
    time.sleep(.5)
    assert other("paste", "text") == original and desk("paste", "text") == before
    desk("copy", "invite")
    time.sleep(.5)
    assert other("paste", "text") == original
    print("Clipboard consent on both sides, old selections and private invite excluded", flush=True)
    for src, dst in ((desk, other), (other, desk)):
        for kind in ("text", "image"):
            expected = src("copy", kind)
            wait(f"shared {kind}", lambda: dst("paste", kind) == expected, 10)
            assert src("paste", kind) == expected
    # Incompressible 4K exceeds Xvfb's single ChangeProperty limit. Both
    # the clipboard writer and repeated pastes must complete via INCR.
    expected = desk("copy", "uhd")
    wait("4K clipboard image", lambda: other("paste", "image") == expected, 45)
    assert other("paste", "image") == expected
    assert other("paste", "text") is False
    latest = other("copy", "text")
    wait("text replaces large image", lambda: desk("paste", "text") == latest, 7)
    desk("copy", "uhd")
    for _ in range(5):
        latest = desk("copy", "text")
    wait("last rapid copy wins", lambda: other("paste", "text") == latest, 6)
    time.sleep(.5)
    assert other("paste", "text") == latest
    print("Bidirectional system clipboard, UTF-8, superseded transfers and exact 4K pixels passed", flush=True)

    desk("copy", "files")
    desk("see", "确认发送", True)
    assert not other("visible", "拒绝接收")
    desk("click", "确认发送", True)
    other("click", "拒绝接收")
    desk("see", "传输已取消")
    assert not other("temp_files") and not other("downloads")
    for src, dst in ((desk, other), (other, desk)):
        expected = src("copy", "files")
        src("click", "确认发送", True)
        dst("click", "接收到剪贴板", True)
        dst("see", "文件已就绪")
        assert dst("paste", "files") == expected and not dst("downloads")
        assert not dst("visible", "确认发送", True)
        text = dst("copy", "text")
        wait("file clipboard replaced", lambda: not dst("temp_files"), 5)
        wait("text after file paste", lambda: src("paste", "text") == text, 5)
    print("Local file refusal, two-way file clipboard, hashes and staging cleanup passed", flush=True)
    other("click", "共享剪贴板", True)
    desk("see", "等待对方开启")
    local = other("copy", "text")
    remote = desk("copy", "text")
    time.sleep(.5)
    assert other("paste", "text") == local and desk("paste", "text") == remote
    desk("click", "共享剪贴板", True)
    desk("see", "两端开启后")
    print("Either side can stop clipboard sharing without breaking mouse input", flush=True)


def desktop(bundle, side):
    isolated()

    run(["gnome-keyring-daemon", "--unlock", "--components=secrets"],
        input=secrets.token_bytes(24).hex().encode())
    run(["gsettings", "set", "org.gnome.desktop.interface", "toolkit-accessibility", "true"])
    activate_accessibility()
    runner = bundle / "directdesk"
    config = Path(os.environ["XDG_CONFIG_HOME"])
    entry = config / "autostart/directdesk-lan-screen.desktop"
    downloads = Path.home() / "Downloads"
    downloads.mkdir()
    config.mkdir(exist_ok=True)
    (config / "user-dirs.dirs").write_text('XDG_DOWNLOAD_DIR="$HOME/Downloads"\n')
    with contextlib.ExitStack() as stack:
        background(stack, ["openbox"])
        client = None
        for line in sys.stdin:
            op, *args = json.loads(line)
            data = True
            try:
                if op in ("launch", "login"):
                    if client:
                        client.terminate()
                        client.wait(timeout=8)
                    cmd = [str(runner)]
                    if op == "login":
                        cmd = shlex.split(next(row[5:] for row in entry.read_text().splitlines()
                                              if row.startswith("Exec=")))
                        assert cmd == [str(runner), "--lan-screen"]
                    client = background(stack, cmd)
                    screen = Screen(client)
                    screen.see("鼠标跨屏")
                    if op == "launch":
                        screen.click("鼠标跨屏")
                        screen.see("启用鼠标跨屏")
                    else:
                        wins = run(["xdotool", "search", "--pid", str(client.pid), "--name", ".+"]).splitlines()
                        assert wins
                        win = wins[-1].decode()
                        def minimized():
                            return b"_NET_WM_STATE_HIDDEN" in run(["xprop", "-id", win, "_NET_WM_STATE"])
                        screen.wait("login starts minimized", minimized, timeout=8)
                elif op == "open":
                    run(["xdotool", "windowactivate", win])
                    screen.click("鼠标跨屏")
                    screen.see("启用鼠标跨屏")
                elif op == "click":
                    screen.click(*args)
                elif op == "see":
                    screen.see(*args)
                elif op == "visible":
                    data = screen.find(*args) is not None
                elif op == "code":
                    def digest():
                        for node in screen.nodes():
                            match = re.search(r"\b\d{5} \d{5}\b", node.name or "")
                            if match:
                                return hashlib.sha256(match[0].encode()).hexdigest()
                    data = screen.wait("pairing comparison", digest, timeout=15)
                elif op == "startup":
                    data = entry.exists()
                elif op == "profile":
                    files = list(config.glob("*/LanScreen/settings.json"))
                    if files:
                        assert files[0].stat().st_mode & 0o077 == 0
                        profile = json.loads(files[0].read_text())
                        assert not set(profile).difference({"enabled", "login", "pair", "id", "clipboard", "keyboard"})
                        data = bool(profile["pair"])
                    else:
                        data = False
                elif op == "phase":
                    known = ["正在跨屏","已连接","等待对方上线","已暂停","重新搜索","检查鼠标权限","自动重试",
                             "正在验证","允许本地网络","局域网端口","等待桌面","已锁定","请连接",
                             "权限已禁用","已取消","正在读取","正在使用中","已失效","已过期"]
                    data = [word for word in known if screen.find(word)]
                elif op == "editor":
                    editor = background(stack, [sys.executable, "-c", EDITOR])
                    editor_id = run(["xdotool", "search", "--sync", "--onlyvisible", "--pid",
                                     str(editor.pid), "--name", "^DirectDesk keyboard test$"]).splitlines()[-1].decode()
                elif op == "focus":
                    run(["xdotool", "windowactivate", "--sync", editor_id, "sleep", ".2"])
                elif op == "typed":
                    data = (Path.home() / "text.digest").read_text()
                elif op == "ctrl":
                    data = pointer(control=True)
                elif op == "close_editor":
                    editor.terminate()
                    editor.wait(timeout=5)
                elif op == "copy":
                    data = copy_selection(stack, *args)
                elif op == "paste":
                    data = selection(*args)
                elif op == "temp_files":
                    data = len(list(Path("/tmp").glob("DirectDesk-paste-*")))
                elif op == "drop":
                    wins = run(["xdotool", "search", "--onlyvisible", "--pid",
                                str(client.pid), "--name", ".+"]).splitlines()
                    data = edge_drop(screen, Path.home(), wins[-1].decode(), *args)
                elif op == "staged":
                    data = sum(f.stat().st_size for f in downloads.iterdir() if f.name.startswith("."))
                elif op == "downloads":
                    data = digests(downloads.iterdir())
                elif op == "pointer":
                    data = pointer()
                elif op == "mouse":
                    run(["xdotool", *map(str, args)])
                elif op == "quit":
                    return
                else:
                    raise ValueError("unknown operation")
                print("LAN_TEST " + json.dumps(data), flush=True)
            except Exception as error:
                # No raw accessibility labels, desktop IDs, secrets or IPs in the log.
                failure = {"error": type(error).__name__, "operation": op, "side": side}
                if client is not None:
                    failure["exit"] = client.poll()
                print("LAN_TEST " + json.dumps(failure), flush=True)
                raise


class Login:
    def __init__(self, stack, bundle, name):
        self.name = name
        cmd = ["ip", "netns", "exec", name, sys.executable, str(HERE),
               str(bundle), "--sandbox", name]
        self.child = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        stack.callback(self.close)

    def __call__(self, *args):
        self.child.stdin.write(json.dumps(args) + "\n")
        self.child.stdin.flush()
        deadline = time.monotonic() + 52
        data = None
        # Desktop portal helpers can write their own notices on stdout.
        while time.monotonic() < deadline:
            if not select.select([self.child.stdout], [], [], max(0, deadline - time.monotonic()))[0]:
                break
            line = self.child.stdout.readline()
            if not line:
                raise RuntimeError(f"{self.name} stopped during {args[0]}")
            if line.startswith(("TIMEOUT ", "Client accessibility nodes", "XDND target")):
                print(line.strip(), flush=True)
            if line.startswith("LAN_TEST "):
                data = json.loads(line[9:])
                break
        if data is None:
            raise RuntimeError(f"no reply from {self.name} during {args[0]}")
        if isinstance(data, dict) and "error" in data:
            raise RuntimeError(f"{self.name} could not perform {args[0]} "
                               f"({data['error']}, client exit={data.get('exit')})")
        return data

    def close(self):
        if self.child.poll() is None:
            self.child.stdin.close()
            try:
                self.child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.child.terminate()
                self.child.wait(timeout=4)


def test(bundle):
    isolated()
    if [name for _, name in socket.if_nameindex()] != ["lo"]:
        raise RuntimeError("refusing to configure an existing network")
    os.environ["LAN_LAB_MOUNT"] = str(os.stat("/proc/self/ns/mnt").st_ino)

    def ip(*args):
        run(["ip", *args])

    for name in SIDES:
        ip("netns", "add", name)
        ip("-n", name, "link", "set", "lo", "up")
    ip("link", "add", "eth0", "netns", "desk", "type", "veth", "peer", "name", "eth0", "netns", "screen")
    for index, name in enumerate(SIDES, 1):
        ip("-n", name, "addr", "add", f"192.168.248.{index}/24", "dev", "eth0")
        ip("-n", name, "link", "set", "eth0", "up")

    with contextlib.ExitStack() as stack:
        desk, other = [Login(stack, bundle, name) for name in SIDES]
        for node in (desk, other):
            node("launch")
            assert not node("startup") and not node("profile")
            node("click", "启用鼠标跨屏")
        print("Two clean GUI logins, discovery opt-in", flush=True)

        def request():
            desk("click", "配对", True)
            assert desk("code") == other("code")
            desk("click", "一致，确认配对")
            desk("see", "等待对方确认")
            assert not desk("profile") and not other("profile")
        request()
        other("click", "拒绝", True)
        desk("see", "配对", True)
        assert not desk("startup") and not other("profile")
        print("SAS comparison, one-sided approval and refusal", flush=True)
        request()
        other("click", "一致，确认配对")

        def ready():
            def online():
                return all(node("visible", "已连接") for node in (desk, other))

            try:
                wait("independent reconnection", online, 12)
            except RuntimeError:
                print("LAN UI states", desk("phase"), other("phase"), flush=True)
                raise
            for node in (desk, other):
                assert node("profile") and node("startup")

        def enter():
            other("mouse", "mousemove", 300, 300)
            desk("mouse", "mousemove", WIDTH - 70, 210)
            time.sleep(.32)
            desk("mouse", "mousemove", WIDTH - 1, 210)
            wait("independent edge crossing", lambda: other("pointer")[:2] == [12, 210], 7)
            desk("mouse", "mousemove_relative", "--", 50, 30)
            wait("independent relative motion", lambda: other("pointer")[:2] == [62, 240], 4)

        ready()
        enter()
        desk("mouse", "mousedown", 1)
        wait("held remote button", lambda: other("pointer")[2], 5)
        ip("-n", "screen", "link", "set", "eth0", "down")
        wait("disconnect releases remote drag", lambda: not other("pointer")[2], 5)
        desk("mouse", "mouseup", 1)
        wait("disconnect releases local pointer", lambda: desk("pointer")[0] > WIDTH - 50, 5)
        print("Authenticated mouse movement and release on cable loss", flush=True)
        ip("-n", "screen", "addr", "del", "192.168.248.2/24", "dev", "eth0")
        ip("-n", "screen", "addr", "add", "192.168.248.9/24", "dev", "eth0")
        ip("-n", "screen", "link", "set", "eth0", "up")
        ready()
        enter()
        desk("mouse", "mousemove_relative", "--", -95, 0)
        wait("seam returns locally", lambda: desk("pointer")[0] > WIDTH - 50, 5)
        print("New DHCP address and automatic reconnect", flush=True)
        for node in (desk, other):
            node("login")

        def auto_crossing():
            # No window activation, page visit, ID or user action on the other
            # machine. Re-approach the edge until discovery has completed.
            if other("pointer")[:2] == [12, 210]:
                return True
            desk("mouse", "mousemove", WIDTH - 70, 210)
            time.sleep(.25)
            desk("mouse", "mousemove", WIDTH - 1, 210)
            time.sleep(.5)
            return other("pointer")[:2] == [12, 210]

        wait("automatic crossing with both login windows minimized", auto_crossing, 15)
        desk("mouse", "key", "--delay", 120, "Escape")
        wait("escape returns locally", lambda: desk("pointer")[0] > WIDTH - 50, 5)
        print("Login entries restored the mouse while both windows remained minimized", flush=True)
        for node in (desk, other):
            node("open")
        ready()
        keyboard_test(desk, other, enter, ready, ip)
        clipboard_test(desk, other)

        def offer(case):
            expected = desk("drop", case)
            assert not other("visible", "拒绝接收")
            desk("click", "确认发送", True)
            other("see", "拒绝接收")
            assert not other("downloads")
            return expected

        offer("reject")
        other("mouse", "mousemove", 350, 320)
        desk("mouse", "mousemove", WIDTH - 70, 210)
        time.sleep(.32)
        desk("mouse", "mousemove", WIDTH - 1, 210)
        desk("see", "正在跨屏")
        desk("mouse", "mousemove_relative", "--", 50, 30)
        time.sleep(.3)
        assert other("pointer") == [350, 320, False]
        desk("mouse", "key", "--delay", 120, "Escape")
        other("click", "拒绝接收")
        desk("see", "传输已取消")
        assert not other("downloads")
        print("LAN transfer declined locally with remote pointer blocked", flush=True)
        offer("offline")
        ip("-n", "screen", "link", "set", "eth0", "down")
        wait("stale LAN acceptance dismissed", lambda: not other("visible", "拒绝接收"), 8)
        assert not other("downloads")
        ip("-n", "screen", "link", "set", "eth0", "up")
        ready()
        # Limit only the virtual Ethernet sender inside the lab. Keep the
        # on-screen pointer usable while a copy is filling the link.
        run(["ip", "netns", "exec", "desk", "tc", "qdisc", "add", "dev", "eth0",
             "root", "netem", "limit", "30", "rate", "24mbit"])
        offer("stream")
        other("click", "保存到下载目录")
        wait("copy in progress", lambda: other("staged") > 0, 7)
        enter()
        assert other("staged") > 0
        desk("mouse", "key", "--delay", 120, "Escape")
        ip("-n", "desk", "link", "set", "eth0", "down")
        wait("discard partial transfer", lambda: other("staged") == 0, 7)
        assert not other("downloads")
        run(["ip", "netns", "exec", "desk", "tc", "qdisc", "del", "dev", "eth0", "root"])
        ip("-n", "desk", "link", "set", "eth0", "up")
        ready()
        print("LAN transfer kept pointer live at 24 Mbit/s and cleaned staging files after loss", flush=True)
        expected = offer("accept")
        other("click", "保存到下载目录")
        desk("see", "文件已发送")
        other("see", "文件已接收")
        assert other("downloads") == expected
        print("LAN transfer reconnect, edge drop, both approvals and SHA-256 passed", flush=True)
        enter()
        desk("mouse", "key", "--delay", 120, "Escape")
        wait("pointer works after transfer", lambda: desk("pointer")[0] > WIDTH - 50, 5)
        other("click", "取消配对", True)
        other("click", "确认取消配对")
        desk("see", "等待对方上线")
        assert not other("startup") and not other("profile")
        other("click", "启用鼠标跨屏")
        time.sleep(3)
        assert not other("profile") and not other("visible", "一致，确认配对")
        desk("click", "取消配对", True)
        desk("click", "确认取消配对")
        assert not desk("startup") and not desk("profile")
        print("Revocation, re-enrollment isolation and startup cleanup passed", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--isolated", action="store_true")
    parser.add_argument("--sandbox", choices=SIDES)
    parser.add_argument("--desktop", choices=SIDES)
    args = parser.parse_args()
    bundle = args.bundle.resolve(strict=True)
    if args.desktop:
        return desktop(bundle, args.desktop)
    if args.sandbox:
        return own_desktop(bundle, args.sandbox)
    if args.isolated:
        return test(bundle)
    cmd = ["bwrap", "--die-with-parent", "--unshare-all", "--unshare-user",
           "--uid", "0", "--gid", "0", "--cap-add", "CAP_NET_ADMIN", "--cap-add", "CAP_SYS_ADMIN",
           "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
           "--tmpfs", "/run", "--dir", "/tmp/session", "--chdir", "/tmp/session",
           "--ro-bind", str(HERE.parent / "fixtures/loginctl"), "/usr/bin/loginctl",
           "--clearenv", "--setenv", "HOME", "/tmp/session", "--setenv", "LANG", "C.UTF-8",
           "--setenv", "PATH", "/usr/sbin:/usr/bin:/sbin:/bin",
           "--setenv", "DIRECTDESK_LAB_PARENT_NET", str(os.stat("/proc/self/ns/net").st_ino),
           "--setenv", "TOKIO_WORKER_THREADS", "2"]
    if os.environ.get("LD_LIBRARY_PATH"):
        cmd += ["--setenv", "LD_LIBRARY_PATH", os.environ["LD_LIBRARY_PATH"]]
    subprocess.run(cmd + [sys.executable, str(HERE), str(bundle), "--isolated"], check=True)


if __name__ == "__main__":
    main()
