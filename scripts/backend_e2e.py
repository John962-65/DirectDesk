"""Real librustdesk sessions in disposable offline Linux network namespaces."""
import argparse
import contextlib
from collections import deque
import json
import os
import re
from pathlib import Path
import secrets
import select
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit

HERE = Path(__file__).resolve()


def wait(label, fn, timeout=45, on_timeout=None):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        result = fn()
        if result:
            return result
        time.sleep(0.2)
    if on_timeout is not None:
        try:
            details = on_timeout()
            if details:
                print(f"TIMEOUT {label}: {details}", flush=True)
        except Exception as error:
            print(
                f"TIMEOUT {label}: diagnostics unavailable ({type(error).__name__})",
                flush=True,
            )
    raise RuntimeError(label)


class Instance:
    def __init__(self, stack, root, label, binary, bins, role="standalone", uid=None, *, manual_routes=False, nat=False):
        self.prefix = ["ip", "netns", "exec", label] if nat else []
        self.dir = root / label
        self.dir.mkdir(mode=0o700)
        side = self.dir / "sidecar"
        side.mkdir()
        # Record only the identity of the exact child created by this instance.
        cli = side / "easytier-cli"
        if role == "service":
            cli.write_text('#!/bin/sh\nset -eu\n'
                           'if [ -f "$DIRECTDESK_LAB/peer-fault" ]; then\n'
                           '  for op do\n'
                           '    if [ "$op" = peer ]; then : > "$DIRECTDESK_LAB/peer-fault-seen"; exit 1; fi\n'
                           '  done\nfi\nexec "$DIRECTDESK_LAB_BIN/easytier-cli" "$@"\n')
            cli.chmod(0o700)
        else:
            cli.symlink_to(bins / "easytier-cli")
        wrapper = side / "easytier-core"
        # In the relay fixture, hold off automatic direct links until we explicitly add UDP.
        manual = 'sed -i -e \'s/^need_p2p = true$/need_p2p = false/\' -e \'/^\\[flags\\]$/a disable_p2p = true\' "$2"\n' if manual_routes else ""
        if nat:
            # Only redirect the external STUN servers. Neither endpoint knows its peer address.
            manual = 'sed -i \'1i stun_servers = ["192.0.2.1:3478", "192.0.2.2:3478"]\\nstun_servers_v6 = []\' "$2"\n'
        wrapper.write_text('#!/bin/sh\nset -eu\numask 077\n'
                           'printf "%s %s\\n" "$$" "$4" > "$DIRECTDESK_LAB/node"\n'
                           + manual + 'exec "$DIRECTDESK_LAB_BIN/easytier-core" "$@"\n')
        wrapper.chmod(0o700)
        control = stack.enter_context(socket.socket(socket.AF_UNIX))
        control.bind(str(self.dir / "control.sock"))
        control.listen()
        control.settimeout(30)
        env = dict(os.environ, DIRECTDESK_LAB=str(self.dir), DIRECTDESK_LAB_BIN=str(bins), DIRECTDESK_LAB_ROLE=role,
                   XDG_CONFIG_HOME=str(self.dir / "config"), XDG_DATA_HOME=str(self.dir / "data"),
                   XDG_SESSION_TYPE="x11",
                   TOKIO_WORKER_THREADS="2", RUST_BACKTRACE="1")
        credentials = {}
        if uid is not None:
            os.chown(self.dir, uid, uid)
            os.chown(self.dir / "control.sock", uid, uid)
            env["HOME"] = env["XDG_RUNTIME_DIR"] = str(self.dir)
            credentials = dict(user=uid, group=uid, extra_groups=[])
        self.errors = tempfile.TemporaryFile()
        stack.callback(self.errors.close)
        self.child = subprocess.Popen([*self.prefix, binary, "--ignored", "--exact", "directlink::tests::isolated::instance",
                                       "--nocapture"], env=env, cwd=self.dir, stdin=subprocess.DEVNULL,
                                      stdout=subprocess.DEVNULL, stderr=self.errors, **credentials)
        stack.callback(self.clean)
        conn, _ = control.accept()
        stack.enter_context(conn)
        conn.settimeout(55)
        self.wire = stack.enter_context(conn.makefile("rwb", buffering=0))

    def clean(self):
        if self.child.poll() is None:
            self.child.kill()
        self.child.wait()

    def call(self, op, **fields):
        self.wire.write(json.dumps(dict(op=op, **fields)).encode() + b"\n")
        packet = self.wire.readline(1048576)
        if not packet:
            self.errors.seek(0)
            diagnostics = self.errors.read().decode(errors="replace")
            # Only print stack symbols, never native diagnostic text or argument values.
            frames = re.findall(r"^\s*\d+: ([a-zA-Z_][a-zA-Z0-9_:<>.]*)", diagnostics, flags=re.M)
            sites = re.findall(r"panicked at ([a-zA-Z_][a-zA-Z0-9_./-]*:\d+:\d+)", diagnostics)
            raise RuntimeError(f"fixture exited {self.child.poll()} during {op}, stack {frames[:18]}, source {sites[:2]}")
        response = json.loads(packet)
        if not response["ok"]:
            raise ValueError(op)
        return response["value"]

    def peers(self):
        try:
            return self.call("list_peers")
        except ValueError:
            return []

    def node(self):
        pid, rpc = (self.dir / "node").read_text().split()
        assert rpc.startswith("127.0.0.1:")
        return int(pid), rpc

    def cli(self, bins, *args):
        _, rpc = self.node()
        # Each rpc endpoint and UUID belongs to this fixture.
        result = subprocess.run([*self.prefix, bins / "easytier-cli", "-p", rpc, "-i", self.uuid, "-o", "json", *args],
                                capture_output=True, timeout=8)
        if result.returncode:
            raise RuntimeError("fixture CLI failed")
        return result.stdout

    def udp_endpoint(self, bins):
        try:
            urls = json.loads(self.cli(bins, "node"))["listeners"]
        except RuntimeError:
            # The launcher records the new PID just before RPC starts.
            return None
        # IPv4 and IPv6 listeners use different ephemeral ports.
        for url in urls:
            if url.startswith("udp://0.0.0.0:"):
                return f"udp://127.0.0.1:{urlsplit(url).port}"
        return None

    def remote_peers(self, bins):
        return [p for p in json.loads(self.cli(bins, "peer")) if p["cost"].lower() != "local"]

    def udp_p2p(self, bins):
        peers = self.remote_peers(bins)
        if len(peers) != 1:
            return False
        peer = peers[0]
        return peer["cost"].lower() == "p2p" and peer["tunnel_proto"].lower() == "udp"

    def exit(self):
        self.call("fixture_exit")
        if self.child.wait(timeout=20):
            raise RuntimeError("test instance did not exit cleanly")


def release_check(fd, timeout=10):
    poll = select.poll()
    poll.register(fd, select.POLLIN)
    if not poll.poll(timeout * 1000):
        raise RuntimeError("owned sidecar survived cleanup")


@contextlib.contextmanager
def udp_link(target, *, delay_seconds=lambda: 0.015):
    """Delay and then cut only the two fixture peers' loopback datagrams."""
    upstream = ("127.0.0.1", urlsplit(target).port)
    stop = threading.Event()
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))

        def deliver():
            downstream = None
            queue = deque()
            while not stop.is_set():
                while queue and queue[0][0] <= time.monotonic():
                    _, data, address = queue.popleft()
                    sock.sendto(data, address)
                delay = max(0, queue[0][0] - time.monotonic()) if queue else 0.1
                if not select.select([sock], [], [], delay)[0]:
                    continue
                data, address = sock.recvfrom(65535)
                if downstream is None and address != upstream:
                    downstream = address
                if address not in (upstream, downstream) or downstream is None:
                    continue
                destination = downstream if address == upstream else upstream
                latency = delay_seconds()
                if latency is not None:
                    queue.append((time.monotonic() + latency, data, destination))

        worker = threading.Thread(target=deliver)
        worker.start()
        try:
            yield f"udp://127.0.0.1:{sock.getsockname()[1]}"
        finally:
            stop.set()
            worker.join()


def path_changes(host, client, relay, bins):
    seed = f"tcp://127.0.0.1:{relay.listen}"

    def expect_route(link, carrier=None):
        for local, remote in ((client, host), (host, client)):
            def observed():
                device = next((p for p in local.peers() if p["id"] == remote.uuid), None)
                if not device or device["link"] != link or device.get("carrier") != carrier:
                    return False
                status = local.call("status")["runtime"]["peers"]
                return next((p for p in status if p["device"] == remote.uuid
                             and p["link"] == link and p.get("carrier") == carrier), None)

            peer = wait("matching device and session route: " + link, observed)
            if link not in ("lan", "p2p"):
                assert peer["loss_percent"] is None, "missing relay loss was reported as measured"
            if link == "pending":
                assert peer["latency_ms"] is None, "unusable route advertised a latency"

    def configure(mode):
        for node in (host, client):
            old = node.node()[0]
            node.call("set_signaling", mode=mode, relays=[seed], transport="kcp")
            wait("sidecar applied new mode", lambda: node.node()[0] != old)
            wait("runtime online", lambda: node.call("status")["runtime"]["phase"] == "online")

    def fresh_frame(label, *, recovering=False):
        result = client.call("fixture_refresh", recovering=recovering)
        assert result["probe_to_frame_ms"] >= result["rtt_ms"]
        print("PASS", label, "on original session", result, flush=True)
        return result

    configure("community")
    expect_route("pending")
    for op in ("connect", "fixture_port"):
        try:
            client.call(op, peer=host.uuid, **({"in_main_window": True} if op == "connect" else {}))
        except ValueError:
            continue
        raise RuntimeError("P2P-only peer opened a session before the direct path was ready")
    assert len(json.loads(client.cli(bins, "port-forward", "list"))["cfgs"]) == 1
    print("PASS discovery through a seed without claiming relay access in P2P-only mode", flush=True)
    configure("self-hosted")
    expect_route("relay")
    host.call("set_controlled", enabled=True)
    port = client.call("fixture_port", peer=host.uuid)
    assert client.call("fixture_handshake", peer=host.uuid, password=host.call("fixture_password"), mode="hold")
    expect_route("relay")
    fresh_frame("authenticated relay frame")

    # The isolated namespace only has loopback, so the direct hop is on-link.
    resume_at = 0.0

    def network_delay():
        return None if time.monotonic() < resume_at else 0.015

    def udp_connection(local, remote):
        for item in json.loads(local.cli(bins, "-v", "peer")):
            if (item.get("route") or {}).get("inst_id") != remote.uuid:
                continue
            for conn in (item.get("peer") or {}).get("conns", []):
                if not conn.get("is_closed") and (conn.get("tunnel") or {}).get("tunnel_type") == "udp":
                    return conn["conn_id"]
        raise AssertionError("Expected a live UDP connection")

    listener = wait("IPv4 UDP listener", lambda: host.udp_endpoint(bins))
    with udp_link(listener, delay_seconds=network_delay) as endpoint:
        started = time.monotonic()
        client.cli(bins, "connector", "add", endpoint)
        expect_route("lan", "udp")
        assert client.call("fixture_port", peer=host.uuid) == port
        assert fresh_frame("UDP P2P upgrade")["rtt_ms"] >= 30, "probe skipped the delayed path"
        upgraded_ms = round((time.monotonic() - started) * 1000)
        # Drop traffic for longer than a single heartbeat timeout. The
        # original transport must survive, including both connection IDs.
        before = udp_connection(client, host), udp_connection(host, client)
        resume_at = time.monotonic() + 2.5
        result = fresh_frame("temporary UDP outage")
        assert result["rtt_ms"] >= 2450, "probe missed the simulated outage"
        assert before == (udp_connection(client, host), udp_connection(host, client))
        expect_route("lan", "udp")
        print("PASS original UDP connection survives a 2.5s outage", flush=True)

        client.cli(bins, "connector", "remove", endpoint)
        started = time.monotonic()
    # Request a fresh frame immediately on loss. Waiting for both route
    # snapshots before probing hides the actual interruption on the wire.
    fresh_frame("relay fallback", recovering=True)
    frame_ms = round((time.monotonic() - started) * 1000)
    expect_route("relay")
    assert client.call("fixture_port", peer=host.uuid) == port
    fallback_ms = round((time.monotonic() - started) * 1000)
    print(f"PASS upgrade={upgraded_ms} ms, first fallback frame={frame_ms} ms, "
          f"both routes confirmed={fallback_ms} ms", flush=True)
    host.call("force_disconnect")
    assert client.call("fixture_held", closed=True)


def private_test(binary, bins, udp=False, routes=False, nat=False):
    assert [name for _, name in socket.if_nameindex()] == ["lo"], "network namespace required"
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        if nat:
            import nat_lab
            seed = nat_lab.setup(stack, bins)
        subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"], input=secrets.token_hex(32).encode(),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        host = Instance(stack, root, "host", binary, bins, manual_routes=routes, nat=nat)
        client = Instance(stack, root, "client", binary, bins, manual_routes=routes, nat=nat)
        nodes = [host, client]
        if routes:
            nodes.append(Instance(stack, root, "relay", binary, bins, manual_routes=True))
        network = {"network_name": "private-lab", "signaling": "lan", "relay_urls": []}
        if nat:
            network.update(signaling="community", relay_urls=[f"tcp://{nat_lab.WAN}:11010"])
        code = host.call("pair_create", network=network, name="receiver")
        for node in nodes[1:]:
            node.call("pair_join", code=code, name=node.dir.name)
        del code
        for node in nodes:
            wait("runtime online", lambda: node.call("status")["runtime"]["phase"] == "online")
            # Read only nonsecret fields of this fixture's own profile. Core secrets live separately.
            config = (node.dir / "profile/config.toml").read_text()
            node.uuid = re.search(r'^node_id = "([a-f0-9-]+)"', config, re.M)[1]
            node.listen = int(re.search(r'"tcp://0\.0\.0\.0:(\d+)"', config)[1])

        if nat:
            nat_lab.verify(host, client, seed, bins, wait)
        elif routes:
            path_changes(host, client, nodes[2], bins)
        else:
            direct_session(host, client, stack, bins, udp)
        for node in reversed(nodes):
            child = os.pidfd_open(node.node()[0])
            stack.callback(os.close, child)
            if node is client:
                node.call("leave_network")
                assert not (node.dir / "profile/config.toml").exists()
            node.exit()
            release_check(child)
            assert not (node.dir / "profile/control.json").exists()
            assert not (node.dir / "profile/easytier.toml").exists()
        print("PASS profile leave, runtime exit and owned child reaping", flush=True)


def reserve_rustdesk_ports(stack):
    rustdesk = stack.enter_context(socket.socket())
    rustdesk.bind(("0.0.0.0", 21118))
    rustdesk.listen()
    discovery = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
    discovery.bind(("0.0.0.0", 21119))
    return rustdesk


def direct_session(host, client, stack, bins, udp):
    rustdesk = reserve_rustdesk_ports(stack)
    previous_udp = None

    def peers():
        nonlocal previous_udp
        endpoint = f"tcp://127.0.0.1:{host.listen}"
        if udp:
            endpoint = wait("IPv4 UDP listener", lambda: host.udp_endpoint(bins))
            if previous_udp:
                client.cli(bins, "connector", "remove", previous_udp)
                wait("old UDP route removed", lambda: not client.remote_peers(bins))
            previous_udp = endpoint
        client.cli(bins, "connector", "add", endpoint)
        wait("authenticated peer", lambda: any(p["id"] == host.uuid for p in client.peers()))
        if udp:
            wait("bidirectional UDP P2P route", udp_route)

    def udp_route():
        return host.udp_p2p(bins) and client.udp_p2p(bins)

    def acl(tcp, udp):
        raw = json.loads(host.cli(bins, "whitelist", "show"))
        assert raw["tcp_ports"] == tcp and raw["udp_ports"] == udp, "unexpected EasyTier ACL"

    def denied(port):
        # A reachable canary stands on the actual destination. No bytes may reach it.
        with socket.socket() as canary:
            canary.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            canary.bind(("127.0.0.1", 21128))
            canary.listen()
            with socket.create_connection(("127.0.0.1", port), timeout=4) as test:
                test.sendall(b"acl")
                assert not select.select([canary], [], [], 1.5)[0], "closed ACL reached canary"

    peers()
    acl(["0"], ["0"])
    port = client.call("fixture_port", peer=host.uuid)
    denied(port)
    print("PASS pair, authenticated route and default zero ACL", flush=True)

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as busy:
        busy.bind(("127.0.0.1", 21128))
        try:
            host.call("set_controlled", enabled=True)
        except ValueError:
            pass
        else:
            raise RuntimeError("busy UDP port opened the ACL")
        acl(["0"], ["0"])

    def handshake():
        host.call("set_controlled", enabled=True)
        acl(["21128"], ["21128"])
        assert client.call("fixture_handshake", peer=host.uuid)

    def desktop_frame():
        assert client.call("fixture_handshake", peer=host.uuid, password=host.call("fixture_password"))
        if udp:
            assert udp_route(), "desktop frame lost its UDP P2P path"

    handshake()
    print("PASS native FlutterSession -> Client::start -> RustDesk authentication challenge", flush=True)
    desktop_frame()
    if udp:
        print("PASS bidirectional EasyTier UDP P2P during RustDesk session", flush=True)
    if "DIRECTDESK_LAB_REQUIRE_HW" in os.environ:
        print("PASS H.264/H.265 hardware session", flush=True)
    print("PASS native password login, PeerInfo and encoded Xvfb desktop frame", flush=True)
    with socket.create_connection(("127.0.0.1", port), timeout=8) as established:
        assert established.recv(4096), "expected RustDesk challenge"
        host.call("set_controlled", enabled=False)
        acl(["0"], ["0"])
        until = time.monotonic() + 0.3
        while time.monotonic() < until and select.select([established], [], [], 0.15)[0]:
            assert established.recv(65536), "revoke cut an established session"
        old, _ = host.node()
        old_fd = os.pidfd_open(old)
        stack.callback(os.close, old_fd)
        host.call("force_disconnect")
        release_check(old_fd)
        # UDP has no FIN. Restore reachability to the replacement peer
        # so the sender can observe the reset of the old forwarded stream.
        if udp:
            wait("new UDP sidecar", lambda: host.node()[0] != old)
            peers()
        established.settimeout(8)
        try:
            while established.recv(65536):
                pass
        except ConnectionResetError:
            pass
    wait("restarted tunnel online", lambda: host.call("status")["runtime"]["phase"] == "online")
    if not udp:
        peers()
    assert client.call("fixture_port", peer=host.uuid) == port
    denied(port)
    client.call("release", peer=host.uuid, service="rustdesk")
    rules = json.loads(client.cli(bins, "port-forward", "list"))["cfgs"]
    anchor = {"ip": {"Ipv4": {"addr": 0x7f000001}}, "port": 0}
    assert len(rules) == 1 and rules[0]["bind_addr"] == rules[0]["dst_addr"] == anchor
    assert client.call("fixture_port", peer=host.uuid) == port
    handshake()
    desktop_frame()
    print("PASS revoke, release-to-zero and a new desktop frame on the same stable port", flush=True)
    old, _ = host.node()
    fd = os.pidfd_open(old)
    stack.callback(os.close, fd)
    signal.pidfd_send_signal(fd, signal.SIGKILL)
    release_check(fd)
    wait("owned sidecar replacement", lambda: host.node()[0] != old)
    wait("recovered runtime", lambda: host.call("status")["runtime"]["phase"] == "online")
    peers()
    assert client.call("fixture_handshake", peer=host.uuid)
    assert not select.select([rustdesk], [], [], 0)[0], "forward reached standalone RustDesk"
    print("PASS owned sidecar crash recovery and protocol reconnect with RustDesk ports reserved", flush=True)


def enable_nvidia(cmd):
    for device in ["/dev/nvidiactl", "/dev/nvidia-uvm", *sorted(Path("/dev").glob("nvidia[0-9]*"))]:
        cmd.extend(["--dev-bind", str(device), str(device)])
    cmd.extend(["--setenv", "DIRECTDESK_LAB_REQUIRE_HW", "1"])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("test_binary", type=Path)
    parser.add_argument("bins", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--nat", action="store_true", help="require automatic hole punching between two NATs")
    mode.add_argument("--routes", action="store_true", help="exercise P2P-only, self-hosted relay and UDP upgrade")
    mode.add_argument("--udp", action="store_true", help="require UDP P2P before and after a desktop frame")
    parser.add_argument("--nvidia", action="store_true", help="allow NVIDIA devices in the lab and require H.264/H.265")
    parser.add_argument("--isolated", action="store_true")
    args = parser.parse_args()
    if args.isolated:
        private_test(args.test_binary, args.bins, args.udp, args.routes, args.nat)
        return
    binary = args.test_binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise RuntimeError("provide the librustdesk test executable from this build")
    # Fresh user, PID, network, device and mount namespaces with private D-Bus and X11.
    # Local SDKs may provide Xvfb outside the host system PATH.
    xvfb = shutil.which("xvfb-run")
    if not xvfb:
        raise RuntimeError("xvfb-run is required for the isolated desktop")
    lab_path = os.pathsep.join(["/usr/sbin", "/usr/bin", "/bin", str(Path(xvfb).resolve().parent)])
    cmd = ["bwrap", "--die-with-parent", "--unshare-all", "--ro-bind", "/", "/",
           "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/run", "--tmpfs", "/tmp",
           "--dir", "/tmp/session", "--chdir", "/tmp/session", "--clearenv",
           "--setenv", "PATH", lab_path, "--setenv", "XDG_RUNTIME_DIR", "/tmp/session",
           "--setenv", "HOME", "/tmp/session"]
    if args.nat:
        # User-namespace capabilities only. The parent network is inaccessible.
        cmd.extend(["--unshare-user", "--uid", "0", "--gid", "0",
                    "--cap-add", "CAP_NET_ADMIN", "--cap-add", "CAP_SYS_ADMIN",
                    "--setenv", "DIRECTDESK_LAB_PARENT_NET", str(os.stat("/proc/self/ns/net").st_ino)])
    if args.nvidia:
        enable_nvidia(cmd)
    if os.environ.get("LD_LIBRARY_PATH"):
        cmd.extend(["--setenv", "LD_LIBRARY_PATH", os.environ["LD_LIBRARY_PATH"]])
    if not args.nat:
        cmd.extend(["dbus-run-session", "--"])
    cmd.extend(["xvfb-run", "-a", "-s", "-screen 0 800x600x24 -nolisten tcp",
                "python3", str(HERE), str(binary), str(args.bins.resolve()), "--isolated"])
    if args.nat:
        cmd.append("--nat")
    elif args.routes:
        cmd.append("--routes")
    elif args.udp:
        cmd.append("--udp")
    subprocess.run(cmd, check=True)


if __name__ == "__main__":
    main()
