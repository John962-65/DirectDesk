"""Drive the unmodified release executable on X11. The receiver has its own X server."""

import argparse
import base64
import contextlib
import http.server
import json
import os
from pathlib import Path
import re
import resource
import secrets
import select
import shutil
import socket
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlparse

from backend_e2e import Instance, release_check, wait

HERE = Path(__file__).resolve()


def run(args, **kwargs):
    return subprocess.run(
        args,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=15,
        **kwargs,
    ).stdout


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


class Screen:
    def __init__(self, pid):
        import pyatspi

        self.at = pyatspi
        self.pid = pid

    def find(self, text, exact=False):
        def visit(node):
            name = node.name or ""
            if name == text if exact else text in name:
                return node
            for child in node:
                if child:
                    found = visit(child)
                    if found:
                        return found

        for app in self.at.Registry.getDesktop(0):
            if app and app.get_process_id() == self.pid:
                found = visit(app)
                if found:
                    return found
        return None

    def see(self, text, exact=False):
        return wait(
            "visible control: " + text, lambda: self.find(text, exact), timeout=30
        )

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


def private(binary, bundle, managed):
    from PIL import ImageGrab

    assert [n for _, n in socket.if_nameindex()] == ["lo"]
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.umask(0o077)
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
    with tempfile.TemporaryDirectory(
        dir="/tmp"
    ) as tmp, contextlib.ExitStack() as stack:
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
                "640x480x24",
                "-ac",
                "-noreset",
                "-nolisten",
                "tcp",
            ],
        )
        wait("receiver display", lambda: Path("/tmp/.X11-unix/X70").exists())
        local_display = os.environ["DISPLAY"]
        os.environ["DISPLAY"] = remote_display
        try:
            host = Instance(stack, root, "host", binary, bins)
            run(["xsetroot", "-solid", "#cc269c"])
        finally:
            os.environ["DISPLAY"] = local_display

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
        host.call("set_controlled", enabled=True)
        hostfd = os.pidfd_open(host.node()[0])
        stack.callback(os.close, hostfd)

        # A copy of the exact runner resolves the bundle relative to its real path.
        app = root / "bundle"
        app.mkdir()
        shutil.copy2(bundle / "rustdesk", app / "rustdesk")
        for part in ["lib", "data"]:
            (app / part).symlink_to(bundle / part)
        (app / "sidecar").mkdir()
        (app / "sidecar/easytier-cli").symlink_to(bins / "easytier-cli")
        wrapper = app / "sidecar/easytier-core"
        wrapper.write_text(
            '#!/bin/sh\numask 077\nprintf "%s\\n" "$$" > "$FIXTURE_PID_FILE"\nexec "$FIXTURE_CORE" "$@"\n'
        )
        wrapper.chmod(0o700)
        client_config = root / "client-config"
        fake_mihomo(stack, client_config)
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
            GDK_BACKEND="x11",
            XDG_SESSION_TYPE="x11",
            LIBGL_ALWAYS_SOFTWARE="1",
            GTK_MODULES="atk-bridge",
        )
        # Register the assistive client before the Flutter engine creates its semantics tree.
        import pyatspi

        pyatspi.Registry.getDesktop(0)
        if managed:
            service = background(stack, [app / "rustdesk", "--service"], env)
            wait("protected service listener", lambda: any(Path("/tmp").glob("*-service/ipc_service")))
        client = background(stack, [app / "rustdesk"], env)
        screen = Screen(client.pid)

        def windows():
            p = subprocess.run(
                [
                    "xdotool",
                    "search",
                    "--onlyvisible",
                    "--pid",
                    str(client.pid),
                    "--name",
                    ".+",
                ],
                capture_output=True,
            )
            return p.stdout.decode().splitlines()

        win = wait("main window", lambda: next(iter(windows()), None))
        run(
            ["xdotool", "windowsize", win, "1100", "800", "windowmove", win, "10", "10"]
        )
        screen.see("尚未加入私有网络")
        if managed:
            screen.see("后台服务托管")
        screen.click("前往配对")
        run(["xdotool", "windowactivate", "--sync", win])
        screen.click("粘贴配对码")
        # The input never occurs in argv or the test log.
        run(
            ["xdotool", "type", "--clearmodifiers", "--delay", "1", "--file", "-"],
            input=invite.encode(),
        )
        # Dart receives key events asynchronously. Wait for the protected editor to
        # consume the entire invite before activating the join action.
        def invite_entered():
            field = screen.find("粘贴配对码")
            return field and field.queryText().characterCount == len(invite)

        wait("pairing input received", invite_entered, timeout=12)
        screen.click("加入网络", exact=True)
        screen.see("退出并切换网络")
        profile = wait(
            "GUI profile",
            lambda: next(client_config.rglob(("DirectDesk-Service" if managed else "DirectDesk") + "/config.toml"), None),
        )
        pidfile = root / "client.pid"
        wait("GUI sidecar", pidfile.is_file)
        clientfd = os.pidfd_open(int(pidfile.read_text()))
        stack.callback(os.close, clientfd)
        if managed:
            pid = int(pidfile.read_text())
            run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
            assert client.wait(timeout=20) == 0
            assert service.poll() is None and not select.select([clientfd], [], [], 0)[0]
            # Reopening the real Flutter runner must attach to the same profile and child.
            client = background(stack, [app / "rustdesk"], env)
            screen = Screen(client.pid)
            screen.see("后台服务托管")
            screen.click("配对与网络")
            screen.see("退出并切换网络")
            assert int(pidfile.read_text()) == pid
            win = wait("reopened window", lambda: next(iter(windows()), None))
            run(["xdotool", "windowactivate", "--sync", win, "key", "alt+F4"])
            assert client.wait(timeout=20) == 0
            assert not select.select([clientfd], [], [], 0)[0]
            service.terminate()
            assert service.wait(timeout=30) == 0
            release_check(clientfd)
            assert not (profile.parent / "control.json").exists()
            host.exit()
            release_check(hostfd)
            print("PASS release Flutter GUI attaches to native service, closes, reattaches to the same Sidecar, and explicit service stop reaps it", flush=True)
            return
        screen.click("显示配对码")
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

        tcp = re.search(r'"tcp://0\.0\.0\.0:(\d+)"', profile.read_text())[1]
        host.cli(bins, "connector", "add", f"tcp://127.0.0.1:{tcp}")
        screen.click("设备")
        screen.click("FixtureReceiver")
        # RustDesk keeps its first-use Direct IP warning before native password authentication.
        screen.see("Insecure connection")
        screen.click("Continue")
        screen.see("Password")
        run(
            ["xdotool", "type", "--clearmodifiers", "--file", "-"],
            input=host.call("fixture_password").encode(),
        )
        run(["xdotool", "key", "Return"])

        def frame(r, g, b):
            pixels = (
                ImageGrab.grab(xdisplay=local_display)
                .convert("RGB")
                .resize((80, 60))
                .getdata()
            )
            return (
                sum(abs(x - r) + abs(y - g) + abs(z - b) < 55 for x, y, z in pixels)
                > 250
            )

        wait("first remote frame on client", lambda: frame(204, 38, 156))
        run(["xsetroot", "-display", remote_display, "-solid", "#26c888"])
        wait("second remote frame on client", lambda: frame(38, 200, 136))
        assert windows() == [win], "native session opened an extra window"
        print(
            "PASS native password and two distinct captured frames in the original window",
            flush=True,
        )

        screen.click("DirectLink", exact=True)
        screen.click("代理与加速")
        screen.see("控制器 · HTTP")
        screen.click("网络诊断")
        screen.click("开始体检")
        screen.see("代理节点命中 · 1")
        screen.see("TUN DIRECT 直出 · 1")
        payload = parse_qs(urlparse(invite).query)["d"][0]
        secret = json.loads(base64.urlsafe_b64decode(payload + "==="))["network_secret"]
        for label, ext in [("导出脱敏 Markdown", "md"), ("导出脱敏 JSON", "json")]:
            screen.click(label)
            output = wait(
                "new sanitized report",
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
                assert report["tunnel"]
        wait(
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
        screen.click("退出并切换", exact=True)
        screen.see("创建私有网络")
        release_check(clientfd)
        assert not profile.exists()
        assert not (profile.parent / "control.json").exists()
        # A new network on the same window must also relinquish a running sidecar at exit.
        pidfile.unlink()
        screen.click("网络名称")
        run(["xdotool", "type", "switched-fixture"])
        screen.click("创建并生成配对码")
        screen.see("退出并切换网络")
        wait("new network sidecar", pidfile.is_file)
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
        print(
            "PASS confirmed leave, second network, normal GUI exit and all owned sidecars reaped",
            flush=True,
        )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("test_binary", type=Path)
    p.add_argument("bundle", type=Path)
    p.add_argument("--isolated", action="store_true")
    p.add_argument("--service", action="store_true", help="launch the release service and reopen the attached window")
    args = p.parse_args()
    binary, bundle = args.test_binary.resolve(strict=True), args.bundle.resolve(
        strict=True
    )
    if args.isolated:
        private(binary, bundle, args.service)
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
        "/usr/bin:/bin",
        "--setenv",
        "TOKIO_WORKER_THREADS",
        "2",
    ]
    if args.service:
        cmd += ["--uid", "0", "--gid", "0"]
    if os.environ.get("LD_LIBRARY_PATH"):
        cmd += ["--setenv", "LD_LIBRARY_PATH", os.environ["LD_LIBRARY_PATH"]]
    subprocess.run(
        cmd
        + [
            "dbus-run-session",
            "--",
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 1200x900x24 -nolisten tcp",
            "/usr/bin/python3",
            str(HERE),
            str(binary),
            str(bundle),
            "--isolated",
        ] + (["--service"] if args.service else []),
        check=True,
    )


if __name__ == "__main__":
    main()
