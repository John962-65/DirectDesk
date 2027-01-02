"""Test an ARM64 controller APK against an isolated Linux desktop and ID server."""
import argparse
import contextlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import xml.etree.ElementTree as ET

from backend_e2e import Instance, release_check, wait

APP = "org.directdesk.client"
ACTIVITY = APP + "/com.carriez.flutter_hbb.MainActivity"
SERIAL = "emulator-5566"


def adb(*args, data=None, check=True, timeout=35):
    return subprocess.run(["adb", "-s", SERIAL, *args], input=data, capture_output=True,
                          check=check, timeout=timeout).stdout


def shell(*args):
    return adb("shell", *args).decode(errors="replace").strip()


@contextlib.contextmanager
def emulator(width, height, density):
    sdk = Path(os.environ["ANDROID_HOME"])
    image = "system-images/android-34/google_apis/x86_64/"
    if not (sdk / image / "system.img").is_file():
        raise RuntimeError("Install the API 34 Google APIs x86_64 image with ARM64 translation")
    root = Path(os.environ["ANDROID_AVD_HOME"])
    device = root / "ddtest.avd"
    device.mkdir(parents=True)
    (root / "ddtest.ini").write_text(f"avd.ini.encoding=UTF-8\npath={device}\ntarget=android-34\n")
    (device / "config.ini").write_text(f"""AvdId=ddtest
avd.ini.displayname=DirectDeskTest
abi.type=x86_64
hw.cpu.arch=x86_64
hw.cpu.ncore=4
hw.keyboard=yes
hw.ramSize=2304
hw.gpu.enabled=yes
hw.gpu.mode=swiftshader_indirect
hw.lcd.width={width}
hw.lcd.height={height}
hw.lcd.density={density}
disk.dataPartition.size=4G
image.sysdir.1={image}
tag.id=google_apis
tag.display=Google APIs
PlayStore.enabled=false
showDeviceFrame=no
hw.audioInput=no
""")
    subprocess.run(["adb", "start-server"], capture_output=True, check=True)
    proc = subprocess.Popen([sdk / "emulator/emulator", "-avd", "ddtest", "-port", "5566",
                             "-no-window", "-no-audio", "-no-snapshot", "-no-metrics",
                             "-no-boot-anim", "-feature", "-Vulkan", "-gpu", "swiftshader_indirect", "-accel", "on",
                             "-camera-back", "none", "-camera-front", "none"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 420
        while time.monotonic() < deadline and proc.poll() is None:
            # adbd may be online before the shell is usable on a cold boot.
            # Keep the overall boot deadline while retrying read-only probes.
            with contextlib.suppress(subprocess.TimeoutExpired):
                if (adb("shell", "getprop", "sys.boot_completed", check=False, timeout=8).strip() == b"1"
                        and adb("shell", "getprop", "init.svc.bootanim", check=False, timeout=8).strip() == b"stopped"):
                    break
            time.sleep(2)
        else:
            raise RuntimeError("Android 14 emulator failed to boot")
        if "arm64-v8a" not in shell("getprop", "ro.product.cpu.abilist").split(","):
            raise RuntimeError("ARM64 translation unavailable")
        yield
    finally:
        with contextlib.suppress(subprocess.TimeoutExpired):
            adb("emu", "kill", check=False, timeout=6)
        try:
            proc.wait(timeout=12)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        subprocess.run(["adb", "kill-server"], capture_output=True)


def nodes(package=APP):
    # Only query the disposable AVD. Failed dumps must never reuse a stale
    # accessibility tree from the previous screen.
    path = "/sdcard/dd-view.xml"
    shell("rm", "-f", path)
    try:
        adb("shell", "uiautomator", "dump", path, check=False, timeout=12)
    except subprocess.TimeoutExpired:
        return []
    xml = adb("exec-out", "cat", path, check=False)
    try:
        root = ET.fromstring(xml)
    except ET.ParseError:
        return []
    return [node.attrib for node in root.iter("node") if node.get("package") == package]


def control(label, tree=None):
    for item in nodes() if tree is None else tree:
        if label == "password":
            match = item.get("password") == "true"
        elif label == "id":
            match = item["class"].endswith("EditText") and item.get("password") == "false"
        else:
            match = label in (item.get("text"), item.get("content-desc"), item.get("tooltip"))
        if match:
            return item
    return None


def activate(item):
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", item["bounds"]))
    shell("input", "tap", str((x1 + x2) // 2), str(y1 + min(60, (y2 - y1) // 2)))
    time.sleep(0.5)


def start_app():
    def focus():
        shell("input", "keyevent", "KEYCODE_WAKEUP")
        shell("wm", "dismiss-keyguard")
        shell("am", "start", "-W", "-n", ACTIVITY)

    focus()
    last_focus = time.monotonic()

    def editor():
        nonlocal last_focus
        tree = nodes()
        # A cold boot can leave the launcher or keyguard in front. Avoid
        # relaunching while the ARM translation layer starts the first view.
        if not tree and time.monotonic() - last_focus > 12:
            focus()
            last_focus = time.monotonic()
        return control("id", tree)

    def summary():
        tree = nodes()
        # Report only counts and flags. IDs, text and the window title stay private.
        running = bool(adb("shell", "pidof", APP, check=False).strip())
        windows = shell("dumpsys", "window", "windows")
        focused = any("mCurrentFocus" in line and APP in line for line in windows.splitlines())
        return dict(app_nodes=len(tree), editable=sum(n["class"].endswith("EditText") for n in tree),
                    running=running, focused=focused)

    return wait("ID field", editor, timeout=150, on_timeout=summary)


def configure(authority):
    # Forward only the two fixture ports into this loopback-only AVD.
    shell("am", "force-stop", APP)
    adb("root")
    time.sleep(2)
    adb("wait-for-device")
    assert shell("id", "-u") == "0"
    for port in ("port", "relay"):
        endpoint = "tcp:" + str(authority[port])
        adb("reverse", endpoint, endpoint)
    profile = "/data/data/" + APP + "/app_flutter/"
    owner = shell("stat", "-c", "%u", profile)
    assert owner.isdecimal() and int(owner) >= 10000
    path = profile + "DirectDesk_local.toml"
    adb("shell", "-T", "cat > " + path, data=b'[options]\ntouch-mode = "Y"\n')
    shell("chown", owner + ":" + owner, path)
    shell("chmod", "600", path)
    shell("restorecon", path)
    review_setup(authority, profile + "DirectDesk2.toml")


def review_setup(authority, profile):
    import qrcode

    # The AVD has no camera. Exercise the same QR parser via Android's
    # image picker, with just one image in the disposable photo library.
    data = {
        "api": "",
        "host": f'127.0.0.1:{authority["port"]}',
        "key": authority["authority"],
        "relay": f'127.0.0.1:{authority["relay"]}',
    }
    raw = "config=" + json.dumps(data, separators=(",", ":"))
    image = io.BytesIO()
    qrcode.make(raw).convert("RGB").save(image, format="PNG")
    picture = "/sdcard/Pictures/DirectDesk-setup.png"
    adb("shell", "-T", "cat > " + picture, data=image.getvalue())
    shell("am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", "file://" + picture)
    shell("pm", "grant", APP, "android.permission.CAMERA")
    start_app()

    def thumbnail():
        return next((n for n in nodes("com.google.android.providers.media.module")
                     if n["resource-id"].endswith("/icon_thumbnail")), None)

    def review():
        return any(data["host"] in n.get("text", "") for n in nodes())

    def accepted():
        stored = adb("exec-out", "cat", profile, check=False)
        return all(data[field].encode() in stored for field in ("host", "relay", "key"))

    for confirm in (False, True):
        activate(wait("open scanner", lambda: control("扫码配置 ID 服务")))
        activate(wait("open photo picker", lambda: control("从相册选择配置码")))
        activate(wait("select setup code", thumbnail))
        wait("review imported ID server", review)
        assert not accepted(), "server changed before user confirmation"
        actions = ("确定", "OK") if confirm else ("取消", "Cancel")
        activate(wait("server review action", lambda: next(
            (n for n in nodes() if (n.get("content-desc") or n.get("text")) in actions), None)))
        wait("close server review", lambda: not review())
        if confirm:
            wait("confirmed ID directory", accepted)
        else:
            assert not accepted(), "server changed after cancelling"
    print("PASS Android QR setup, cancel preserved settings, explicit approval saved the directory", flush=True)


def dismiss_fullscreen_guide():
    # Android 14 can place a dimmed system overlay above the first video
    # frame on a fresh tablet. Only acknowledge this exact system tutorial.
    system = nodes("android")
    if any(n.get("resource-id") == "android:id/immersive_cling_title" for n in system):
        for node in system:
            if node.get("resource-id") == "android:id/ok":
                activate(node)
                return


def shows(color, size):
    raw = adb("exec-out", "screencap")
    width, height = struct.unpack_from("<II", raw)
    assert (width, height) == size
    pixels = memoryview(raw)[-width * height * 4:]
    red, green, blue = color
    hits = sum(abs(pixels[i] - red) + abs(pixels[i + 1] - green) +
               abs(pixels[i + 2] - blue) < 48 for i in range(0, len(pixels), 68))
    return hits > 12000


def check_keys(landscape):
    # Observe only a synthetic field inside this Xvfb. The fixture reports
    # expected key names, never user content or arbitrary key codes.
    receiver = """
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk

window = Gtk.Window(title="DirectDeskMobileKeys")
entry = Gtk.Entry()
window.add(entry)
window.show_all()
entry.grab_focus()

def key(widget, event):
    if event.keyval == Gdk.KEY_Escape:
        print("Esc", flush=True)
    if event.keyval == Gdk.KEY_Tab:
        print("Tab", flush=True)
    if event.keyval == Gdk.KEY_a and event.state & Gdk.ModifierType.CONTROL_MASK:
        print("Ctrl+A", flush=True)
    return True

entry.connect("key-press-event", key)
Gtk.main()
"""
    with contextlib.ExitStack() as scope:
        app = subprocess.Popen(["/usr/bin/python3", "-c", receiver], stdout=subprocess.PIPE)
        scope.callback(app.wait, 5)
        scope.callback(app.terminate)
        win = subprocess.check_output(["xdotool", "search", "--sync", "--onlyvisible", "--name",
                                      "^DirectDeskMobileKeys$"], timeout=10).splitlines()[0]
        subprocess.run(["xdotool", "windowfocus", "--sync", win], check=True, timeout=5)
        for label in ("Esc", "Tab", "Ctrl+A"):
            if label == "Ctrl+A":
                tab = wait("shortcut row", lambda: control("Tab"), timeout=24)
                left, top, right, bottom = map(int, re.findall(r"\d+", tab["bounds"]))
                x, y = (left + right) // 2, (top + bottom) // 2
                # The tablet wraps shortcuts into a vertical scroller.
                # Keep the swipe inside the keys, clear of the touchpad.
                swipe = (x, top + 145, x, top + 14) if landscape else (415, y, 105, y)
                for _ in range(6):
                    item = control(label)
                    if item:
                        left, top, right, bottom = map(int, re.findall(r"\d+", item["bounds"]))
                        if right - left >= 60 and bottom - top >= 36:
                            break
                    shell("input", "touchscreen", "swipe", *map(str, swipe), "400")
                    time.sleep(0.6)
            activate(wait("mobile key " + label, lambda: control(label), timeout=30))
            assert select.select([app.stdout], [], [], 5)[0], "missing key " + label
            assert app.stdout.readline().strip() == label.encode(), "unexpected key"
    print("PASS Android Esc, Tab and Ctrl+A reached the isolated receiver", flush=True)


def check_session(host, width, height):
    configure(host.call("fixture_id_service"))
    activate(start_app())
    shell("input", "text", "123456789")
    shell("input", "keyevent", "66")
    activate(wait("native password challenge", lambda: control("password")))
    password = host.call("fixture_password")
    assert password.isalnum()
    adb("shell", "-T", data=("input text " + password + "\n").encode())
    time.sleep(1)
    field = control("password")
    assert field and len(field.get("text", "")) == len(password)
    del password
    shell("input", "keyevent", "66")

    def frame(color):
        if shows(color, (width, height)):
            return True
        if width > height:
            dismiss_fullscreen_guide()
        return False

    wait("first Android frame", lambda: frame((204, 38, 156)), timeout=50)
    subprocess.run(["xsetroot", "-solid", "#26b66f"], check=True)
    wait("second Android frame", lambda: frame((38, 182, 111)), timeout=15)
    print("PASS signed ID login, native password authentication and two Android desktop frames", flush=True)
    def cursor_x():
        output = subprocess.check_output(["xdotool", "getmouselocation", "--shell"])
        return int(re.search(rb"^X=(\d+)$", output, re.MULTILINE)[1])

    # A size-1 tap used to be redispatched as a second finger on Android.
    # Start in the middle, so both taps must actually move the pointer.
    subprocess.run(["xdotool", "mousemove", "400", "300"], check=True)
    time.sleep(1)
    for direction in (-1, 1):
        x = width // 2 + direction * 175
        shell("input", "touchscreen", "tap", str(x), str(height // 2))
        wait("Android tap delivered to receiver", lambda: direction * (cursor_x() - 400) > 40, timeout=8,
             on_timeout=lambda: dict(first_tap=direction < 0, center=cursor_x() == 400))
    print("PASS two single-finger taps moved the receiver's X11 pointer", flush=True)
    activate(wait("open DirectDesk touchpad", lambda: control("触控板与快捷键"), timeout=20))
    pad = wait("mobile virtual mouse", lambda: control("单指移动 · 双指滚动"), timeout=12)
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", pad["bounds"]))
    x, y = (x1 + x2) // 2, (y1 + y2) // 2
    before = cursor_x()
    shell("input", "touchscreen", "swipe", str(x), str(y), str(x - 120), str(y), "400")
    wait("touchpad moved remote pointer", lambda: cursor_x() < before - 25, timeout=8)
    tree = wait("mobile control buttons", lambda: nodes(), timeout=30)
    for name in ("左键", "右键", "Esc", "Tab"):
        assert control(name, tree), "unreachable mobile control"
    check_keys(width > height)
    activate(wait("collapse DirectDesk touchpad", lambda: control("收起触控板"), timeout=12))
    print("PASS Android touchpad moved the remote pointer independently of absolute touch", flush=True)
    shell("am", "force-stop", APP)


def private(args):
    if [name for _, name in socket.if_nameindex()] != ["lo"] or os.stat("/proc/self/ns/net").st_ino == args.parent:
        raise RuntimeError("Private emulator network required")
    width, height, density = (1280, 800, 160) if args.tablet else (720, 1440, 320)
    with emulator(width, height, density), tempfile.TemporaryDirectory(dir="/tmp") as tmp, contextlib.ExitStack() as stack:
        # Only this in-memory AVD is changed. Long ARM cold starts can
        # otherwise outlast the default screen timeout.
        shell("settings", "put", "system", "screen_off_timeout", "1800000")
        for scale in ("window_animation_scale", "transition_animation_scale", "animator_duration_scale"):
            shell("settings", "put", "global", scale, "0")
        shell("input", "keyevent", "KEYCODE_WAKEUP")
        shell("wm", "dismiss-keyguard")
        shell("am", "start", "-W", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.HOME")
        adb("install", args.apk, timeout=120)
        start_app()
        activate(control("连接"))
        wait("invalid ID rejection", lambda: control("请输入有效的设备 ID"))
        print("PASS installed ARM64 APK, cold launch and empty ID rejection", flush=True)
        subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"],
                       input=secrets.token_hex(32).encode(), check=True, capture_output=True)
        host = Instance(stack, Path(tmp), "host", args.test_binary, args.bins)
        host.call("pair_create", network=dict(network_name="mobile-test", signaling="lan", relay_urls=[]),
                  name="FixtureReceiver")
        wait("receiver ready", lambda: host.call("status")["runtime"]["phase"] == "online")
        fd = os.pidfd_open(host.node()[0])
        stack.callback(os.close, fd)
        host.call("set_controlled", enabled=True)
        subprocess.run(["xsetroot", "-solid", "#cc269c"], check=True)
        try:
            check_session(host, width, height)
        finally:
            host.exit()
            release_check(fd)
        print("PASS receiver shutdown and child exit", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("test_binary", type=Path)
    parser.add_argument("bins", type=Path)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--tablet", action="store_true", help="run with a landscape 1280×800 tablet")
    parser.add_argument("--parent", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.parent is not None:
        private(args)
        return
    sdk = Path(os.environ["ANDROID_HOME"]).resolve(strict=True)
    env = {
        "PATH": os.pathsep.join([str(sdk / "platform-tools"), os.environ["PATH"]]),
        "HOME": "/tmp/session",
        "ANDROID_HOME": str(sdk),
        "ANDROID_USER_HOME": "/tmp/session/.android",
        "ANDROID_AVD_HOME": "/tmp/session/avd",
        "XDG_RUNTIME_DIR": "/tmp/session",
        "LD_LIBRARY_PATH": os.environ.get("LD_LIBRARY_PATH", ""),
        "LC_ALL": "C.UTF-8",
    }
    if not shutil.which("xvfb-run") or not Path("/dev/kvm").exists():
        raise RuntimeError("Install Xvfb and enable KVM access")
    command = ["bwrap", "--unshare-all", "--die-with-parent", "--ro-bind", "/", "/",
               "--dev", "/dev", "--dev-bind", "/dev/kvm", "/dev/kvm", "--proc", "/proc",
               "--tmpfs", "/tmp", "--tmpfs", "/run", "--dir", "/tmp/session",
               "--chdir", "/tmp/session", "--clearenv"]
    for key, value in env.items():
        command.extend(["--setenv", key, value])
    command.extend(["dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 800x600x24 -nolisten tcp",
                    "python3", Path(__file__).resolve(), args.test_binary.resolve(strict=True),
                    args.bins.resolve(strict=True), args.apk.resolve(strict=True),
                    "--parent", str(os.stat("/proc/self/ns/net").st_ino)])
    if args.tablet:
        command.append("--tablet")
    subprocess.run(command, check=True, timeout=660)


if __name__ == "__main__":
    main()
