"""Two private networks with real Linux conntrack, a shared seed and local STUN."""
import json
import os
import select
import socket
import struct
import subprocess
import threading
import time
from urllib.parse import urlsplit

from spike_node import identity, lab

# All three routes are RFC 5737 documentation prefixes. There is no external uplink.
WAN = "192.0.2.1"
OTHER = "192.0.2.2"
LOSSY_STUN = "192.0.2.3"
GATEWAYS = {"host": "192.0.2.10", "client": "192.0.2.20"}


def gateway(name, lan):
    router = f"gw-{name}"
    outside = f"to-{name}"

    def ip(*args):
        subprocess.run(["ip", *args], check=True)

    for ns in (router, name):
        ip("netns", "add", ns)
        ip("-n", ns, "link", "set", "lo", "up")

    ip("link", "add", outside, "type", "veth", "peer", "name", "wan0", "netns", router)
    ip("link", "set", outside, "master", "wan", "up")
    ip("-n", router, "addr", "add", f"{GATEWAYS[name]}/24", "dev", "wan0")
    ip("-n", router, "link", "set", "wan0", "up")
    ip("-n", router, "link", "add", "lan0", "type", "veth", "peer", "name", "eth0", "netns", name)
    ip("-n", router, "addr", "add", f"{lan}.1/24", "dev", "lan0")
    ip("-n", router, "link", "set", "lan0", "up")
    ip("-n", name, "addr", "add", f"{lan}.2/24", "dev", "eth0")
    ip("-n", name, "link", "set", "eth0", "up")
    ip("-n", name, "route", "add", "default", "via", f"{lan}.1")
    # Reproduce a TUN policy which takes unbound IPv4 UDP, including STUN.
    # A socket bound to eth0 skips the fake default and reaches the real NAT.
    ip("-n", name, "link", "add", "test-tun", "type", "dummy")
    ip("-n", name, "link", "set", "test-tun", "up")
    ip("-n", name, "route", "add", "default", "dev", "test-tun", "table", "211")
    ip("-n", name, "rule", "add", "pref", "90", "ipproto", "udp", "lookup", "211")
    for extra, expected in (([], "test-tun"), (["oif", "eth0"], "eth0")):
        route = subprocess.check_output(["ip", "-n", name, "-j", "route", "get", WAN,
                                         "ipproto", "udp", *extra])
        if json.loads(route)[0]["dev"] != expected:
            raise RuntimeError("invalid UDP policy fixture")
    ip("netns", "exec", router, "sysctl", "-q", "-w", "net.ipv4.ip_forward=1")
    # Drop unsolicited WAN traffic before the gateway can reply with port
    # unreachable. Inbound forwarding requires an established flow. The direct
    # chain holds back peer traffic during the discovery-only negative check.
    subprocess.run(["ip", "netns", "exec", router, "nft", "-f", "-"], check=True, text=True, input="""
table ip fixture {
    chain input {
        type filter hook input priority filter; policy accept;
        iifname "wan0" drop
    }
    chain direct {
        type filter hook forward priority -10; policy accept;
        ip daddr { 192.0.2.10, 192.0.2.20 } drop
    }
    chain forward {
        type filter hook forward priority filter; policy drop;
        iifname "lan0" oifname "wan0" ip daddr 192.0.2.0/24 accept
        iifname "wan0" oifname "lan0" ct state established,related accept
    }
    chain translate {
        type nat hook postrouting priority srcnat;
        oifname "wan0" masquerade
    }
}
""")


def start_stun(stack):
    # The clients only need a Binding success response with their mapped
    # address. Requests for a changed source would fail the inbound filter.
    listeners = []
    for address in (WAN, OTHER, LOSSY_STUN):
        sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        sock.bind((address, 3478))
        listeners.append(sock)
    stop = threading.Event()

    def serve():
        attempts = {}
        while not stop.is_set():
            for sock in select.select(listeners, [], [], 0.2)[0]:
                packet, src = sock.recvfrom(2048)
                if src[0] not in GATEWAYS.values() or len(packet) < 20 or packet[:2] != b"\x00\x01":
                    continue
                if packet[4:8] != b"\x21\x12\xa4\x42":
                    continue
                if packet[20:24] == b"\x00\x03\x00\x04" and packet[24:28] != bytes(4):
                    continue
                ipv4 = int.from_bytes(socket.inet_aton(src[0]), "big")
                mapped = struct.pack("!HHHHI", 0x20, 8, 1, src[1] ^ 0x2112, ipv4 ^ 0x2112A442)
                response = b"\x01\x01\x00\x0c" + packet[4:20] + mapped
                if sock.getsockname()[0] == LOSSY_STUN:
                    # Drop the first packet. Then use a stale transaction,
                    # a Binding Error, and a valid reply from a different
                    # source. Only the third request gets a usable reply.
                    key = (src, packet[8:20])
                    attempts[key] = attempts.get(key, 0) + 1
                    if attempts[key] == 1:
                        continue
                    if attempts[key] == 2:
                        sock.sendto(response[:8] + bytes(12) + mapped, src)
                        sock.sendto(b"\x01\x11" + response[2:], src)
                        listeners[0].sendto(response, src)
                        continue
                sock.sendto(response, src)

    worker = threading.Thread(target=serve)
    worker.start()
    stack.callback(worker.join)
    stack.callback(stop.set)


def setup(stack, bins):
    parent = os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    if not parent or parent == str(os.stat("/proc/self/ns/net").st_ino) or socket.if_nameindex() != [(1, "lo")]:
        raise RuntimeError("a fresh private network namespace is required")
    # Abstract D-Bus sockets cannot cross network namespaces. Use a socket
    # on the private tmpfs so both credential-store clients reach the same bus.
    bus = stack.enter_context(subprocess.Popen(
        ["dbus-daemon", "--nofork", "--session", "--address=unix:path=/tmp/session/bus", "--print-address=1"],
        stdout=subprocess.PIPE, text=True))
    stack.callback(bus.terminate)
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
    subprocess.run(["ip", "link", "add", "wan", "type", "bridge"], check=True)
    subprocess.run(["ip", "link", "set", "wan", "up"], check=True)
    for address in (WAN, OTHER, LOSSY_STUN):
        subprocess.run(["ip", "addr", "add", address + "/24", "dev", "wan"], check=True)
    gateway("host", "198.51.100")
    gateway("client", "203.0.113")
    start_stun(stack)
    # The seed has an unrelated credential and only participates as shared infrastructure.
    start = stack.enter_context(lab())
    seed = start(bins, identity(), "198.18.0.1", "fixture-seed", private=False,
                 listen=f"tcp://{WAN}:11010", extra_flags={"relay_all_peer_rpc": True})
    seed.ready()
    return seed


def punched(node, other, bins):
    peer = next((p for p in node.peers() if p["id"] == other.uuid), None)
    if not peer or peer["link"] != "p2p" or peer.get("carrier") != "udp":
        return False
    for entry in json.loads(node.cli(bins, "-v", "peer")):
        route = entry.get("route") or {}
        if route.get("inst_id") != other.uuid:
            continue
        remote = entry.get("peer") or {}
        if remote.get("directly_connected_conns"):
            return False
        for conn in remote.get("conns", []):
            tunnel = conn.get("tunnel") or {}
            addr = tunnel.get("resolved_remote_addr") or tunnel.get("remote_addr") or {}
            if (not conn.get("is_closed") and tunnel.get("tunnel_type") == "udp"
                    and urlsplit(addr.get("url", "")).hostname == GATEWAYS[other.dir.name]):
                return True
    return False


def guest_ice(host, client):
    # Unbound UDP still goes to test-tun. The STUN mapping and all peer
    # checks must use the same uplink without policy changes on either host.
    from concurrent.futures import ThreadPoolExecutor

    for name in GATEWAYS:
        route = subprocess.check_output(["ip", "-n", name, "-j", "route", "get", WAN, "ipproto", "udp"])
        assert json.loads(route)[0]["dev"] == "test-tun"
    for trickle in (False, True):
        started = time.monotonic()
        offer = client.call("fixture_guest_ice", stage="offer", stun=LOSSY_STUN, trickle=trickle)
        answer = host.call("fixture_guest_ice", stage="answer", endpoint=offer, stun=LOSSY_STUN, trickle=trickle)
        local = remote = None
        if trickle:
            # Signal only fresh mappings, discarding the first set and every host address.
            local = client.call("fixture_guest_ice", stage="late_mapping")
            remote = host.call("fixture_guest_ice", stage="late_mapping")
        assert time.monotonic() - started >= 2.8, "accepted stale STUN response"
        with ThreadPoolExecutor(max_workers=1) as pool:
            server = pool.submit(host.call, "fixture_guest_ice", stage="echo", candidate=local)
            assert client.call("fixture_guest_ice", stage="connect", endpoint=answer, candidate=remote)
            assert server.result(timeout=18)
        host.call("fixture_guest_ice", stage="close")
        mode = "late mappings only" if trickle else "legacy SDP"
        print(f"PASS ID WebRTC echo through dual NAT and TUN after lost and stale STUN responses ({mode})", flush=True)


def verify(host, client, seed, bins, wait):
    def connected():
        return punched(host, client, bins) and punched(client, host, bins)

    def nat(node):
        info = json.loads(node.cli(bins, "node")).get("stun_info") or {}
        return info.get("udp_nat_type")

    def pending(node, other):
        return any(p["id"] == other.uuid and p["link"] == "pending" for p in node.peers())

    def summary():
        return [{"nat": nat(n), "seed": [c.get("status") for c in json.loads(n.cli(bins, "connector", "list"))],
                 "paths": [(p["link"], p.get("carrier")) for p in n.peers()]} for n in (host, client)]

    # EasyTier 2.6.4 reports PortRestricted as 5. First verify the negative case
    # with working signaling but no route for application traffic.
    wait("port-restricted NATs and pending routes",
         lambda: nat(host) == nat(client) == 5 and pending(host, client) and pending(client, host),
         timeout=60, on_timeout=summary)
    try:
        client.call("fixture_port", peer=host.uuid)
    except ValueError:
        pass
    else:
        raise AssertionError("unexpected relay in community mode")
    print("PASS both port-restricted NATs, seed-only discovery and blocked data path", flush=True)
    started = time.monotonic()
    for name in GATEWAYS:
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "flush", "chain", "ip", "fixture", "direct"],
                       check=True)
    wait("automatic bidirectional UDP hole punching", connected, timeout=80, on_timeout=summary)
    elapsed = round((time.monotonic() - started) * 1000)
    print(f"PASS automatic UDP P2P in {elapsed} ms after permitting peer traffic", flush=True)
    host.call("set_controlled", enabled=True)
    port = client.call("fixture_port", peer=host.uuid)
    assert client.call("fixture_handshake", peer=host.uuid, password=host.call("fixture_password"), mode="hold")
    seed.close()
    assert seed.process.poll() is not None

    def isolated():
        for node, other in [(host, client), (client, host)]:
            if any(c.get("status") == 0 for c in json.loads(node.cli(bins, "connector", "list"))):
                return False
            peers = node.call("status")["runtime"]["peers"]
            if not any(p["device"] == other.uuid and p["link"] == "p2p" and p.get("carrier") == "udp"
                       for p in peers):
                return False
        return connected()

    # The discovery connection and the two route snapshots change asynchronously.
    # Keep the original authenticated video stream, with no reconnect or new login.
    wait("both peers on UDP without a seed", isolated, timeout=18, on_timeout=summary)
    client.call("fixture_refresh")
    # Span EasyTier's five-second preferred-connection refresh. Both the
    # desktop event and the full list must still show the common UDP carrier.
    deadline = time.monotonic() + 6
    while time.monotonic() < deadline:
        if not isolated():
            raise RuntimeError(f"UDP carrier disappeared during active session: {summary()}")
        time.sleep(0.5)
    result = client.call("fixture_refresh")
    assert isolated()
    assert client.call("fixture_port", peer=host.uuid) == port
    print("PASS live RustDesk frame after stopping shared signaling", result, flush=True)
    guest_ice(host, client)
