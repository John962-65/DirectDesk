"""Run the machine owner, native display agent, attached GUI bridge and a peer in private namespaces."""
import argparse
import contextlib
import fcntl
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import select
import socket
import subprocess
import tempfile
import threading
import time

from backend_e2e import Instance, release_check, reserve_rustdesk_ports, wait


def controller(stack, config):
    class Controller(http.server.BaseHTTPRequestHandler):
        tun = {"enable": True, "route-exclude-address": ["198.51.100.0/24"]}

        def do_GET(self):
            body = json.dumps({"tun": self.tun}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_PATCH(self):
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert set(data) == {"tun"} and set(data["tun"]) <= {"enable", "route-exclude-address"}
            assert data["tun"].get("enable", True)
            self.tun.update(data["tun"])
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Controller)
    stack.callback(server.server_close)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    directory = config / "mihomo"
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "config.yaml").write_text(f"external-controller: 127.0.0.1:{server.server_port}\n")
    return Controller.tun


def private(binary, bins, accounts):
    assert os.geteuid() == 0 and [n for _, n in socket.if_nameindex()] == ["lo"]
    os.umask(0o077)
    subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"],
                   input=secrets.token_bytes(32).hex().encode(), check=True, capture_output=True)
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        owner = 12001 if accounts else None
        seat = Path("/run/fixture-seat")
        if accounts:
            root.chmod(0o711)
            seat.write_text("12002")
            seat.chmod(0o644)
            subprocess.run([binary, "--ignored", "--exact", "directlink::tests::isolated::rejects_unprivileged_service"],
                           user=12002, group=12002, extra_groups=[], cwd="/tmp", check=True,
                           stdout=subprocess.DEVNULL)
        host = Instance(stack, root, "service", binary, bins, "service")
        tun = controller(stack, host.dir / "config")
        client = Instance(stack, root, "peer", binary, bins)
        agent = Instance(stack, root, "display", binary, bins, "agent")
        if accounts:
            other = Instance(stack, root, "other-window", binary, bins, "gui", uid=12002)
            assert other.call("status")["managed"]
            seat.write_text(str(owner))
        gui = Instance(stack, root, "window", binary, bins, "gui", uid=owner)
        assert gui.call("status")["managed"]
        invite = gui.call("pair_create", network={"network_name": "service-lab", "signaling": "lan",
                                                  "relay_urls": []}, name="receiver")
        client.call("pair_join", code=invite, name="controller")
        del invite
        for node in [host, client]:
            wait("network online", lambda: node.call("status")["runtime"]["phase"] == "online")
            profile = (node.dir / "profile/config.toml").read_text()
            node.uuid = re.search(r'^node_id = "([a-f0-9-]+)"', profile, re.M)[1]
            node.listen = int(re.search(r'"tcp://0\.0\.0\.0:(\d+)"', profile)[1])

        def peers():
            client.cli(bins, "connector", "add", f"tcp://127.0.0.1:{host.listen}")
            wait("peer visible", lambda: any(p["id"] == host.uuid for p in client.peers()))

        def login(mode, **extra):
            assert client.call("fixture_handshake", peer=host.uuid, mode=mode, **extra)

        # Restore an old, already paired and controlled machine with RustDesk running.
        gui.call("set_controlled", enabled=True)
        previous = host.dir / "profile/config.toml"
        current = previous.read_text()
        gui.call("stop")
        setting = "[services.rustdesk]\nport = 21128"
        assert setting in current
        reserve_rustdesk_ports(stack)

        def reject_migration(profile):
            previous.write_text(profile)
            try:
                gui.call("start")
            except ValueError:
                assert previous.read_text() == profile
                return
            raise AssertionError("unsafe profile migration accepted")

        legacy = current.replace(setting, "[services.rustdesk]\nport = 21118")
        conflict = legacy.replace("[services.ssh]\nport = 22\n", "[services.ssh]\nport = 21128\n")
        assert conflict != legacy
        reject_migration(conflict)
        with (previous.parent / "owner.lock").open("r+") as owner_lock:
            fcntl.flock(owner_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            reject_migration(legacy)

        custom = "[services.rustdesk]\nport = 24128"
        previous.write_text(current.replace(setting, custom))
        gui.call("start")
        wait("custom service online", lambda: host.call("status")["runtime"]["phase"] == "online")
        assert custom in previous.read_text()
        acl = json.loads(host.cli(bins, "whitelist", "show"))
        assert acl["tcp_ports"] == ["24128"] == acl["udp_ports"]
        gui.call("stop")
        print("PASS port conflict, owner lock and custom port preservation", flush=True)

        previous.write_text(legacy)
        gui.call("start")
        wait("migrated service online", lambda: host.call("status")["runtime"]["phase"] == "online")
        assert setting in previous.read_text()
        assert gui.call("status")["controlled"]
        peers()
        port = client.call("fixture_port", peer=host.uuid)
        child_pid, _ = host.node()
        fd = os.pidfd_open(child_pid)
        stack.callback(os.close, fd)
        assert not gui.call("trust_status")["enabled"]
        login("prompt")
        login("hold", password=agent.call("fixture_password"))
        gui.call("shutdown")
        gui.exit()
        assert host.node()[0] == child_pid and not select.select([fd], [], [], 0)[0]
        subprocess.run(["xsetroot", "-solid", "#102040"], check=True, capture_output=True)
        assert client.call("fixture_held", closed=False)
        print("PASS native password desktop and surviving frame after attached GUI exit", flush=True)

        if accounts:
            seat.write_text("12002")
            for op, params in [("pair_code", {}), ("set_trust_mode", {"enabled": True}), ("leave_network", {})]:
                try:
                    other.call(op, **params)
                except ValueError:
                    continue
                raise AssertionError(f"another local account performed {op}")
            subprocess.run(["xsetroot", "-solid", "#204010"], check=True, capture_output=True)
            assert client.call("fixture_held", closed=False)
            other.exit()
            seat.write_text(str(owner))
            print("PASS ordinary user attaches to root, false service and secondary account denied; display stream survives switch", flush=True)
        gui = Instance(stack, root, "next-window", binary, bins, "gui", uid=owner)
        gui.call("set_trust_mode", enabled=True)
        key = client.call("device_key")
        gui.call("trust_device", peer=client.uuid, public_key=key)
        login("hold")
        probes = client.call("fixture_idle")
        assert probes >= 2
        assert client.call("fixture_refresh")["rtt_ms"] >= 0
        print(f"PASS trusted desktop idle for 34 s with {probes} heartbeats and a fresh frame", flush=True)
        gui.call("revoke_trust", peer=client.uuid)
        login("prompt")
        gui.call("trust_device", peer=client.uuid, public_key=key)
        login("frame")
        gui.call("set_trust_mode", enabled=False)
        login("prompt")
        gui.call("force_disconnect")
        assert client.call("fixture_held", closed=True)
        release_check(fd)
        print("PASS pinned-device desktop frame, per-device revoke, global disable and forced established-stream EOF", flush=True)

        wait("restart online", lambda: host.call("status")["runtime"]["phase"] == "online")
        peers()
        assert client.call("fixture_port", peer=host.uuid) == port
        acl = json.loads(host.cli(bins, "whitelist", "show"))
        assert acl["tcp_ports"] == ["21128"] == acl["udp_ports"]
        rules = json.loads(host.cli(bins, "port-forward", "list"))["cfgs"]
        assert any(r["bind_addr"]["port"] == 0 and r["dst_addr"] == r["bind_addr"] for r in rules)
        pid, _ = host.node()
        small = ["198.51.100.0/24"]
        wait("proxy baseline", lambda: len(tun["route-exclude-address"]) > 1)
        tun["route-exclude-address"] = small.copy()
        subprocess.run(["ip", "link", "add", "lab0", "type", "dummy"], check=True, capture_output=True)
        subprocess.run(["ip", "addr", "add", "192.0.2.1/24", "dev", "lab0"], check=True, capture_output=True)
        subprocess.run(["ip", "link", "set", "lab0", "up"], check=True, capture_output=True)
        subprocess.run(["ip", "route", "add", "default", "via", "192.0.2.2", "dev", "lab0"], check=True, capture_output=True)
        wait("prompt proxy repair on link change", lambda: len(tun["route-exclude-address"]) > 1, timeout=10)
        assert small[0] in tun["route-exclude-address"] and tun["enable"] and host.node()[0] == pid
        login("frame", password=agent.call("fixture_password"))
        print("PASS isolated NIC and route change repairs reset Mihomo exclusions without replacing the child; ACL, anchor and stable port verified", flush=True)
        # Both peers share this namespace. Restore its loopback-only routing before
        # testing RPC recovery so a restarted peer cannot bind to the dummy gateway.
        subprocess.run(["ip", "link", "delete", "lab0"], check=True, capture_output=True)
        assert [name for _, name in socket.if_nameindex()] == ["lo"]
        fault = host.dir / "peer-fault"
        observed = host.dir / "peer-fault-seen"
        fault.touch()
        wait("RPC failure observed", observed.exists)
        time.sleep(3)
        assert host.node()[0] == pid
        fault.unlink()
        # Online is cached and deliberately survives a transient RPC failure.
        # Keep the fault clear across a full supervisor poll (1 s when
        # unhealthy, 2 s when healthy), verifying live RPC on both sides.
        def healthy():
            assert host.node()[0] == pid
            return any(peer["id"] == client.uuid for peer in host.peers())

        wait("service sees peer after transient RPC failure", healthy)
        recovered = time.monotonic()
        login("frame", password=agent.call("fixture_password"))
        wait("successful supervisor interval",
             lambda: time.monotonic() - recovered >= 2.1 and healthy())
        assert host.node()[0] == pid
        observed.unlink()
        previous = os.pidfd_open(pid)
        stack.callback(os.close, previous)
        started = time.monotonic()
        fault.touch()
        wait("second RPC failure observed", observed.exists)
        release_check(previous, timeout=45)
        elapsed = time.monotonic() - started
        assert elapsed >= 12, f"premature restart after {elapsed:.3f} seconds"
        print(f"MEASURE continuous RPC outage before restart {elapsed:.3f} s", flush=True)
        fault.unlink()
        wait("service rebuilt its child", lambda: host.node()[0] != pid)
        wait("restored runtime", lambda: host.call("status")["runtime"]["phase"] == "online")
        peers()
        assert client.call("fixture_port", peer=host.uuid) == port
        acl = json.loads(host.cli(bins, "whitelist", "show"))
        assert acl["tcp_ports"] == ["21128"] == acl["udp_ports"]
        rules = json.loads(host.cli(bins, "port-forward", "list"))["cfgs"]
        assert any(r["bind_addr"]["port"] == 0 and r["dst_addr"] == r["bind_addr"] for r in rules)
        login("frame", password=agent.call("fixture_password"))
        print("PASS transient RPC failure preserves child; sustained failure restores ACL, anchor and desktop access", flush=True)
        owned = os.pidfd_open(host.node()[0])
        stack.callback(os.close, owned)
        gui.exit()
        agent.exit()
        host.exit()
        release_check(owned)
        assert not (host.dir / "profile/control.json").exists()
        client.exit()
        print("PASS explicit service stop reaps owned sidecar", flush=True)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("binary", type=Path)
    p.add_argument("bins", type=Path)
    p.add_argument("--isolated", action="store_true")
    p.add_argument("--accounts", action="store_true",
                   help="exercise two OS users in a private root-owned PID, network and mount namespace")
    a = p.parse_args()
    if a.isolated:
        return private(a.binary, a.bins, a.accounts)
    binary = a.binary.resolve(strict=True)
    bins = a.bins.resolve(strict=True)
    scripts = Path(__file__).resolve().parent
    with tempfile.TemporaryDirectory() as tmp:
        cmd = ["bwrap", "--die-with-parent"]
        if a.accounts:
            if os.geteuid() != 0:
                cmd = ["sudo", "-n", "--", *cmd]
            cmd += ["--unshare-pid", "--unshare-net", "--unshare-ipc", "--unshare-uts", "--unshare-cgroup-try"]
            # Only the sandbox sees this seat. RustDesk looks up loginctl by absolute path.
            loginctl = Path(tmp) / "loginctl"
            loginctl.write_text('#!/bin/sh\ncase "$*" in\n'
                                '\'\') echo "1 $(cat /run/fixture-seat) fixture seat0";;\n'
                                '*State*) echo State=active;;\n*Type*) echo Type=x11;;\n'
                                '*LockedHint*) echo LockedHint=yes;;\nesac\n')
            loginctl.chmod(0o755)
        else:
            cmd += ["--unshare-all", "--uid", "0", "--gid", "0"]
        cmd += ["--cap-add", "CAP_NET_ADMIN", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                "--perms", "01777", "--tmpfs", "/tmp", "--tmpfs", "/run", "--tmpfs", "/opt", "--dir", "/opt/lab",
                "--ro-bind", str(binary), "/opt/lab/test", "--ro-bind", str(bins), "/opt/lab/sidecar",
                "--ro-bind", str(scripts), "/opt/lab/scripts", "--dir", "/tmp/session", "--chdir", "/tmp/session",
                "--clearenv", "--setenv", "PATH", "/usr/sbin:/usr/bin:/bin", "--setenv", "HOME", "/tmp/session",
                "--setenv", "XDG_RUNTIME_DIR", "/tmp/session"]
        if a.accounts:
            cmd += ["--ro-bind", str(loginctl), "/usr/bin/loginctl"]
            for cap in ("SETUID", "SETGID", "CHOWN", "DAC_OVERRIDE", "SYS_PTRACE"):
                cmd += ["--cap-add", "CAP_" + cap]
        libs = []
        for directory in filter(None, os.environ.get("LD_LIBRARY_PATH", "").split(":")):
            mount = f"/opt/lab/lib{len(libs)}"
            cmd += ["--ro-bind", str(Path(directory).resolve(strict=True)), mount]
            libs.append(mount)
        if libs:
            cmd += ["--setenv", "LD_LIBRARY_PATH", ":".join(libs)]
        subprocess.run(cmd + ["dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 800x600x24 -nolisten tcp",
                              "python3", "/opt/lab/scripts/service_e2e.py", "/opt/lab/test", "/opt/lab/sidecar",
                              "--isolated"] + (["--accounts"] if a.accounts else []), check=True)


if __name__ == "__main__":
    main()
