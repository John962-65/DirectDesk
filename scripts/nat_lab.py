"""Two private networks with real Linux conntrack, a shared seed and local STUN."""
from collections import deque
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
ALT_EGRESS = "192.0.2.30"
GATEWAYS = {"host": "192.0.2.10", "client": "192.0.2.20"}


def gateway(name, lan, *, tun=True):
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
    if tun:
        # Reproduce a TUN policy which takes unbound IPv4 UDP, including STUN.
        # A socket bound to eth0 skips the fake default and reaches the real NAT.
        ip("-n", name, "link", "add", "test-tun", "type", "dummy")
        ip("-n", name, "link", "set", "test-tun", "up")
        ip("-n", name, "route", "add", "default", "dev", "test-tun", "table", "211")
        ip("-n", name, "rule", "add", "pref", "90", "ipproto", "udp", "lookup", "211")
    for extra, expected in (([], "test-tun" if tun else "eth0"), (["oif", "eth0"], "eth0")):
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


def start_stun(stack, *, backup, profile):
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
        pending = deque()
        while not stop.is_set():
            while pending and pending[0][0] <= time.monotonic():
                _, server, reply, target = pending.popleft()
                server.sendto(reply, target)
            delay = max(0, pending[0][0] - time.monotonic()) if pending else 0.2
            for sock in select.select(listeners, [], [], delay)[0]:
                packet, src = sock.recvfrom(2048)
                if src[0] not in (*GATEWAYS.values(), ALT_EGRESS) or len(packet) < 20 or packet[:2] != b"\x00\x01":
                    continue
                if packet[4:8] != b"\x21\x12\xa4\x42":
                    continue
                if packet[20:24] == b"\x00\x03\x00\x04" and packet[24:28] != bytes(4):
                    continue
                ipv4 = int.from_bytes(socket.inet_aton(src[0]), "big")
                mapped = struct.pack("!HHHHI", 0x20, 8, 1, src[1] ^ 0x2112, ipv4 ^ 0x2112A442)
                response = b"\x01\x01\x00\x0c" + packet[4:20] + mapped
                if profile:
                    # Reply in reverse configuration order during parallel
                    # discovery. The later single-socket sample must still
                    # contact the three destinations in a stable order.
                    lag = {WAN: 0.06, OTHER: 0.03, LOSSY_STUN: 0.0}[sock.getsockname()[0]]
                    pending.append((time.monotonic() + lag, sock, response, src))
                    pending = deque(sorted(pending, key=lambda entry: entry[0]))
                    continue
                if sock.getsockname()[0] == OTHER and backup:
                    # Lose the first binding. The usable carrier then answers
                    # 90 ms behind the fast exit on the same socket's retry.
                    key = (src, packet[8:20])
                    if key not in attempts:
                        attempts[key] = 1
                        continue
                    pending.append((time.monotonic() + 0.09, sock, response, src))
                    continue
                # The multi-egress fixture has one responsive low-block
                # binding. Ordinary requests exercise the lossy responder.
                if sock.getsockname()[0] == LOSSY_STUN and src != (GATEWAYS["client"], 49001):
                    # Drop the first packet. Then use a stale transaction,
                    # a Binding Error, and a valid reply from a different
                    # source and one without a mapping. Only the third
                    # request gets a usable reply.
                    key = (src, packet[8:20])
                    attempts[key] = attempts.get(key, 0) + 1
                    if attempts[key] == 1:
                        continue
                    if attempts[key] == 2:
                        sock.sendto(response[:8] + bytes(12) + mapped, src)
                        sock.sendto(b"\x01\x11" + response[2:], src)
                        listeners[0].sendto(response, src)
                        sock.sendto(b"\x01\x01\x00\x00" + packet[4:20], src)
                        continue
                sock.sendto(response, src)

    worker = threading.Thread(target=serve)
    worker.start()
    stack.callback(worker.join)
    stack.callback(stop.set)


def setup_network(stack, *, client_tun=True, backup=False, profile=False):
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
    gateway("client", "203.0.113", tun=client_tun)
    start_stun(stack, backup=backup, profile=profile)


def setup(stack, bins):
    setup_network(stack)
    # The seed has an unrelated credential and only participates as shared infrastructure.
    start = stack.enter_context(lab())
    seed = start(bins, identity(), "198.18.0.1", "fixture-seed", private=False,
                 listen=f"tcp://{WAN}:11010", extra_flags={"relay_all_peer_rpc": True})
    seed.ready()
    return seed


def allow_peer_traffic():
    for name in GATEWAYS:
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "flush", "chain", "ip", "fixture", "direct"],
                       check=True)


def desktop_network(stack, client_tun, *, backup=False, profile=False, tcp=False):
    setup_network(stack, client_tun=client_tun, backup=backup, profile=profile)
    # Separate TCP-only wire for the signed directory and relay. Neither
    # ICE nor a host candidate may short-circuit the two NATs on this link.
    subprocess.run(["ip", "link", "add", "id0", "netns", "host", "type", "veth",
                    "peer", "name", "id0", "netns", "client"], check=True)
    for name, address, other in (("host", "198.18.0.1", "client"), ("client", "198.18.0.2", "host")):
        subprocess.run(["ip", "-n", name, "addr", "add", address + "/30", "dev", "id0"], check=True)
        subprocess.run(["ip", "-n", name, "link", "set", "id0", "up"], check=True)
        subprocess.run(["ip", "netns", "exec", name, "nft", "-f", "-"], check=True, text=True,
                       input="""table inet lab {
    chain input {
        type filter hook input priority filter; policy accept;
        iifname "id0" meta l4proto != tcp drop
    }
}
""")
        if not tcp:
            # UDP-only regressions must not pass via a new TCP connection.
            subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "insert", "rule",
                            "ip", "fixture", "forward", "ip", "daddr", GATEWAYS[other],
                            "meta", "l4proto", "tcp", "drop"], check=True)
        # Count only incoming UDP that has traversed the other gateway.
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "insert", "rule", "ip",
                        "fixture", "forward", "iifname", "wan0", "ip", "saddr", GATEWAYS[other],
                        "ip", "protocol", "udp", "ct", "state", "established", "counter"], check=True)


def simultaneous_tcp():
    """Strict random UDP on both gateways, TCP preserves outbound ports."""
    for name, other in (("host", "client"), ("client", "host")):
        cmd = ["ip", "netns", "exec", "gw-" + name]
        # Delay both initial SYNs so they cross in flight, never opening
        # an unsolicited listener. No direct TCP path on the ID network.
        subprocess.run(cmd + ["tc", "qdisc", "add", "dev", "wan0", "root", "netem", "delay", "25ms"],
                       check=True)
        subprocess.run(cmd + ["nft", "-f", "-"], check=True, text=True, input=f"""
insert rule ip fixture translate oifname "wan0" ip protocol udp snat to {GATEWAYS[name]}:2048-65534 fully-random
insert rule ip fixture forward iifname "wan0" ip saddr {GATEWAYS[other]} ip protocol tcp ct state established counter
""")


def tcp_observer(stack, port, *, translated=("host", "client")):
    """The local test ID service observes a high TCP port over the WAN.
    Its login path stays on id0. Both gateways keep their strict filters.
    """
    # Only the directory lookup (never the adjacent NAT test) uses id0.
    subprocess.run(["ip", "netns", "exec", "client", "nft", "-f", "-"], check=True, text=True, input=f"""
table ip testid {{
    chain to_directory {{
        type nat hook output priority -100;
        ip daddr {WAN} tcp dport {port} dnat to 198.18.0.1
    }}
    chain login {{
        type nat hook postrouting priority srcnat;
        oifname "id0" ip daddr 198.18.0.1 tcp dport {port} masquerade
    }}
}}
""")
    for name in translated:
        # A different randomized table on each gateway. Keep the same
        # translation for connections from the same local source port.
        import random
        sample = random.SystemRandom().sample(range(61001, 65535), 4096)
        entries = ", ".join(f"{k} : {v}" for k, v in enumerate(sample))
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                       input=f'insert rule ip fixture translate oifname "wan0" ip protocol tcp '
                             f'snat to {GATEWAYS[name]}:(tcp sport & 0xfff) map {{ {entries} }}\n',
                       text=True, check=True)
    listener = stack.enter_context(socket.socket())
    listener.bind((WAN, port - 1))
    listener.listen()
    listener.settimeout(0.2)
    stop = threading.Event()
    observations = set()

    def response(port):
        # Encode the peer port as a protobuf varint, including low ports
        # that the desktop will reject for an outbound trial.
        value = bytearray()
        while port >= 128:
            value.append((port & 127) | 128)
            port >>= 7
        value.append(port)
        field = b"\x08" + value
        message = b"\xaa\x01" + bytes([len(field)]) + field
        return bytes([len(message) << 2]) + message

    def serve():
        while not stop.is_set():
            try:
                connection, (ip, external) = listener.accept()
            except socket.timeout:
                continue
            with connection:
                connection.settimeout(1)
                try:
                    # A framed, empty TestNatRequest followed by TestNatResponse.
                    if ip not in GATEWAYS.values() or connection.recv(4, socket.MSG_WAITALL) != b"\x0c\xa2\x01\x00":
                        continue
                    observations.add(ip)
                    connection.sendall(response(external))
                except (ConnectionError, socket.timeout):
                    # A winning ICE path can cancel an observation.
                    continue

    worker = threading.Thread(target=serve)
    worker.start()
    stack.callback(worker.join)
    stack.callback(stop.set)
    return observations


def stride_gateways(mode):
    """Opposite allocation strides. None of the observed STUN ports can receive peer data."""
    scale = 10 if mode == "ice-nat-wide" else 1
    allocations = {"client": (43000, 3 * scale), "host": (46000, -2 * scale)}

    def mapped(name, index):
        base, step = allocations[name]
        extra = {"ice-nat-skip": step, "ice-nat-shift": 1}.get(mode, 0)
        return base + index * step + (extra if index == 3 else 0)

    for name, peer in (("client", "host"), ("host", "client")):
        expected = mapped(peer, 3)
        rules = [
            f'insert rule ip fixture forward iifname "lan0" ip daddr {GATEWAYS[peer]} udp dport != {expected} drop',
            f'insert rule ip fixture forward iifname "lan0" ip daddr {GATEWAYS[peer]} udp sport != 2048-15872 drop',
        ]
        for index, target in enumerate((WAN, OTHER, LOSSY_STUN, GATEWAYS[peer])):
            rules.append(f'insert rule ip fixture translate oifname "wan0" ip daddr {target} '
                         f'udp sport 2048-15872 snat to {GATEWAYS[name]}:{mapped(name, index)}')
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"], check=True,
                       text=True, input="\n".join(rules) + "\n")


def reciprocal_gateways(variable):
    """Only open the fixture peer path for a successfully bound alias.

    Use deterministic irregular translations at STUN and a port-preserving
    last hop. The test must pass through the rendezvous and authenticated ICE
    without making CI depend on a random collision.
    """
    fixed = "host" if variable == "client" else "client"
    wan, peer = GATEWAYS[variable], GATEWAYS[fixed]
    rules = [
        "add set ip fixture offered { type inet_service; flags dynamic; size 512; }",
        f'insert rule ip fixture forward iifname "lan0" ip daddr {peer} meta l4proto udp udp sport != @offered drop',
        f'insert rule ip fixture forward iifname "lan0" ip daddr {peer} udp sport 32768-65534 '
        'udp length 28 @th,64,32 0x00110000 @th,96,32 0x2112a442 add @offered { udp sport }',
    ]
    for address, base in zip((WAN, OTHER, LOSSY_STUN), (22000, 31000, 26500)):
        rules.append(f'insert rule ip fixture translate oifname "wan0" ip daddr {address} '
                     f'udp sport 2048-15872 snat to {wan}:{base}')
    subprocess.run(["ip", "netns", "exec", "gw-" + variable, "nft", "-f", "-"],
                   check=True, text=True, input="\n".join(rules) + "\n")


def dual_pool_gateways(*, rotate=False):
    """Only the selected outbound trial socket reuses its STUN mapping.

    The later match requires retiring unconfirmed sockets under a low
    per-process descriptor limit. Ordinary ICE and predictions cannot pass.
    """
    winner = 360 if rotate else 8
    for name, other in (("host", "client"), ("client", "host")):
        wan, peer = GATEWAYS[name], GATEWAYS[other]
        rules = [
            "add set ip fixture offered { type inet_service; flags dynamic; size 1024; }",
            "add set ip fixture winner { type inet_service; flags dynamic; size 1; }",
            f'insert rule ip fixture forward iifname "lan0" ip daddr {peer} udp sport != @winner drop',
            f'insert rule ip fixture forward iifname "lan0" ip daddr {peer} udp dport 22000 '
            'udp length 28 @th,64,32 0x00110000 @th,96,32 0x2112a442 '
            f'add @offered {{ udp sport }} numgen inc mod 1024 {winner} add @winner {{ udp sport }}',
            f'insert rule ip fixture translate oifname "wan0" ip daddr {peer} '
            f'udp sport @winner snat to {wan}:22000',
        ]
        if rotate:
            rules.append(f'insert rule ip fixture translate oifname "wan0" udp dport 3478 '
                         f'snat to {wan}:22032-22255 fully-random')
        for address, port in zip((WAN, OTHER, LOSSY_STUN), (22000, 22031, 22014)):
            rules.append(f'insert rule ip fixture translate oifname "wan0" ip daddr {address} '
                         f'udp sport 2048-15872 snat to {wan}:{port}')
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                       check=True, text=True, input="\n".join(rules) + "\n")


def narrow_window():
    """On the private WAN bridge, require simultaneous first UDP checks."""
    # The first datagram arms a short window. A matching reverse packet
    # opens both directions for this pair. Retransmitting a missed first
    # check never reopens the window. The local STUN service is unaffected.
    parent = os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    if not parent or parent == str(os.stat("/proc/self/ns/net").st_ino):
        raise RuntimeError("private WAN required")
    subprocess.run(["nft", "-f", "-"], check=True, text=True, input="""
table bridge crossing {
    set attempted { type ipv4_addr . inet_service . ipv4_addr . inet_service; flags dynamic; size 1024; }
    set pending { type ipv4_addr . inet_service . ipv4_addr . inet_service; flags dynamic,timeout; timeout 8ms; size 1024; }
    set ready { type ipv4_addr . inet_service . ipv4_addr . inet_service; flags dynamic; size 1024; }
    chain approve {
        ip protocol udp add @ready { ip saddr . udp sport . ip daddr . udp dport }
        ip protocol udp add @ready { ip daddr . udp dport . ip saddr . udp sport }
        counter accept
    }
    chain check {
        ip saddr . udp sport . ip daddr . udp dport @ready accept
        ip saddr . udp sport . ip daddr . udp dport @attempted drop
        ip daddr . udp dport . ip saddr . udp sport @pending jump approve
        add @attempted { ip saddr . udp sport . ip daddr . udp dport } add @pending { ip saddr . udp sport . ip daddr . udp dport } counter drop
    }
    chain forward {
        type filter hook forward priority filter; policy accept;
        ip daddr { 192.0.2.10, 192.0.2.20 } ip protocol udp jump check
    }
}
""")


def simultaneous_pairs():
    data = subprocess.check_output(["nft", "-j", "list", "chain", "bridge", "crossing", "approve"])
    return sum(expr["counter"]["packets"] for item in json.loads(data)["nftables"]
               for expr in item.get("rule", {}).get("expr", []) if "counter" in expr)


def competing_desktop_paths(*, ipv6=False, fast_ipv6=False, stun_only=None, tcp=False):
    """Expose one extra host route and independently shape the IPv4 mappings."""
    subprocess.run(["ip", "link", "add", "path0", "netns", "host", "type", "veth",
                    "peer", "name", "path0", "netns", "client"], check=True)
    host_delay, nat_delay = ("8ms", "175ms") if fast_ipv6 else ("175ms", "15ms")
    if tcp:
        host_delay = "30ms"
    elif stun_only == "v6":
        host_delay = "3ms"
    elif stun_only == "v4":
        host_delay = "30ms"
    for name, suffix in (("host", 1), ("client", 2)):
        ip = ["ip", "-n", name]
        if ipv6:
            if stun_only:
                # A middlebox passes connectivity checks but drops the DTLS handshake.
                family = "ipv4" if stun_only == "v4" else "ipv6"
                subprocess.run(["ip", "netns", "exec", name, "nft", "add", "rule", "inet",
                                "lab", "input", "iifname", "path0", "meta", "nfproto", family,
                                "meta", "l4proto", "udp", "@th,96,32", "!=", "0x2112a442", "drop"], check=True)
                if stun_only == "v4":
                    subprocess.run(ip + ["addr", "add", f"198.18.1.{suffix}/30", "dev", "path0"], check=True)
                    subprocess.run(ip + ["rule", "add", "pref", "80", "to", "198.18.1.0/30",
                                         "lookup", "main"], check=True)
            # Keep UDP-only trials independent of IPv6 TCP. In the TCP
            # fixture block UDP, including STUN, and all IPv4 peer traffic.
            rule = ["ip", "netns", "exec", name, "nft", "insert", "rule", "inet", "lab",
                    "input", "iifname", "path0", "ip6", "nexthdr"]
            if tcp:
                subprocess.run(rule + ["udp", "drop"], check=True)
                subprocess.run(rule + ["tcp", "ct", "state", "established", "counter"], check=True)
                subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "insert", "rule",
                                "ip", "fixture", "forward", "iifname", "lan0", "drop"], check=True)
            else:
                subprocess.run(rule + ["tcp", "drop"], check=True)
            subprocess.run(ip + ["addr", "add", f"2001:db8:1::{suffix}/64",
                                 "dev", "path0", "nodad"], check=True)
            subprocess.run(["ip", "netns", "exec", name, "nft", "insert", "rule", "inet",
                            "lab", "input", "iifname", "path0", "ip6", "nexthdr", "udp", "counter"],
                           check=True)
        else:
            subprocess.run(ip + ["addr", "add", f"198.18.1.{suffix}/30", "dev", "path0"], check=True)
            subprocess.run(ip + ["rule", "add", "pref", "80", "to", "198.18.1.0/30",
                                 "lookup", "main"], check=True)
        subprocess.run(ip + ["link", "set", "path0", "up"], check=True)
        for ns, dev, delay in ((name, "path0", host_delay), ("gw-" + name, "wan0", nat_delay)):
            subprocess.run(["ip", "netns", "exec", ns, "tc", "qdisc", "add",
                            "dev", dev, "root", "netem", "delay", delay], check=True)


def competing_ipv6_prefixes():
    """The default IPv6 source and its privacy addresses have no peer route."""
    for name, suffix in (("host", 1), ("client", 2)):
        ip = ["ip", "-n", name, "-6"]
        for seq in range(8):
            subprocess.run(ip + ["addr", "add", f"2001:db8:2::{seq + 1}:{suffix}/64",
                                 "dev", "path0", "nodad"], check=True)
        subprocess.run(ip + ["route", "add", "default", "dev", "path0",
                             "src", f"2001:db8:2::1:{suffix}"], check=True)
        for field in ("saddr", "daddr"):
            subprocess.run(["ip", "netns", "exec", name, "nft", "insert", "rule",
                            "inet", "lab", "input", "iifname", "path0", "ip6", field,
                            "2001:db8:2::/64", "drop"], check=True)


def crowded_interfaces():
    """Add many private IPv4 addresses that compete for the host candidate budget."""
    for name, subnet in (("host", 80), ("client", 81)):
        ip = ["ip", "-n", name]
        subprocess.run(ip + ["link", "add", "containers", "type", "dummy"], check=True)
        subprocess.run(ip + ["link", "set", "containers", "up"], check=True)
        for n in range(32):
            subprocess.run(ip + ["addr", "add", f"10.{subnet}.{n}.1/24", "dev", "containers"], check=True)


def access_nat(name, *, randomize, cellular=False):
    """Insert an isolated home or mobile router before a carrier gateway."""
    parent = os.environ.get("DIRECTDESK_LAB_PARENT_NET")
    if not parent or str(os.stat("/proc/self/ns/net").st_ino) == parent:
        raise RuntimeError("private WAN required")

    def ip(*args):
        subprocess.run(["ip", *args], check=True)

    upstream, lan = {"host": ("100.90.1", "198.51.100.1"), "client": ("100.96.0", "203.0.113.1")}[name]
    carrier = "gw-" + name
    router = "home-" + name
    ip("netns", "add", router)
    ip("-n", carrier, "link", "set", "lan0", "netns", router)
    ip("-n", router, "link", "add", "access0", "type", "veth", "peer", "name", "lan0", "netns", carrier)
    for ns, dev, address in ((carrier, "lan0", upstream + ".1/30"),
                             (router, "access0", upstream + ".2/30"),
                             (router, "lan0", lan + "/24")):
        ip("-n", ns, "addr", "replace", address, "dev", dev)
        ip("-n", ns, "link", "set", dev, "up")
    ip("-n", router, "link", "set", "lo", "up")
    ip("-n", router, "route", "add", "default", "via", upstream + ".1")
    ip("netns", "exec", router, "sysctl", "-q", "-w", "net.ipv4.ip_forward=1")
    mode = "fully-random" if randomize else ""
    subprocess.run(["ip", "netns", "exec", router, "nft", "-f", "-"],
                   check=True, text=True, input=f"""
table ip access {{
    chain forward {{
        type filter hook forward priority filter; policy drop;
        iifname "lan0" oifname "access0" accept
        iifname "access0" oifname "lan0" ct state established,related accept
    }}
    chain translate {{
        type nat hook postrouting priority srcnat;
        oifname "access0" ip protocol udp masquerade {mode}
    }}
}}
""")
    delay = ("32ms", "5ms") if cellular else ("10ms", "2ms")
    ip("netns", "exec", router, "tc", "qdisc", "add", "dev", "access0", "root", "netem", "delay", *delay)


def hotspot():
    access_nat("client", randomize=True, cellular=True)
    # The home gateway lease and a packet from the handset must suffice.
    for name in GATEWAYS:
        block_stun(name)


def symmetric_paths(stack, background, *, name, kind):
    """Destination-dependent, disjoint allocations on both sides of the WAN."""
    for side, other in (("client", "host"), ("host", "client")):
        external = GATEWAYS[side]
        peer = GATEWAYS[other]
        subprocess.run(["ip", "netns", "exec", "gw-" + side, "nft", "-f", "-"],
                       check=True, text=True, input=f"""
insert rule ip fixture translate oifname "wan0" udp dport 3478 snat to {external}:32000-32999 fully-random
insert rule ip fixture translate oifname "wan0" ip daddr {peer} ip protocol udp snat to {external}:63000-64999 fully-random
""")
    if kind is not None:
        lan = "203.0.113.1" if name == "client" else "198.51.100.1"
        router_fixture(stack, background, name, lan, GATEWAYS[name], kind)


class GatewayLease:
    """Apply one temporary UDP mapping inside the isolated router only."""
    def __init__(self, lan, wan, kind):
        self.lan = lan
        self.wan = wan
        self.kind = kind
        self.active = None
        self.confirmed = False
        self.lost_request = None
        self.owner = lan.rsplit(".", 1)[0] + ".2"

    def event(self, event):
        with open("/tmp/session/lease.events", "a", encoding="ascii") as f:
            print(event, file=f)

    def install(self, mapping):
        external, internal, _ = mapping
        if self.active is None:
            subprocess.run(["nft", "-f", "-"], check=True, text=True, input=f"""
add table ip ddlease
add chain ip ddlease receive {{ type nat hook prerouting priority dstnat; }}
add rule ip ddlease receive iifname "wan0" ip daddr {self.wan} udp dport {external} dnat to {self.owner}:{internal}
add chain ip ddlease send {{ type nat hook postrouting priority 90; }}
add rule ip ddlease send oifname "wan0" ip saddr {self.owner} udp sport {internal} snat to {self.wan}:{external}
add chain ip fixture mapped
add rule ip fixture mapped ct status dnat ip daddr {self.owner} udp dport {internal} accept
add rule ip fixture forward jump mapped
""")
            self.active = mapping
        assert self.active == mapping

    def remove(self):
        subprocess.run(["nft", "-f", "-"], check=True, text=True, input="""
delete table ip ddlease
flush chain ip fixture mapped
""")
        self.active = None
        self.event("delete")

    def pmp(self, server, request, addr):
        assert addr[0] == self.owner
        if request == bytes(2):
            server.sendto(struct.pack("!BBHI4s", 0, 128, 0, 1234, socket.inet_aton(self.wan)), addr)
            return
        if request[:2] == bytes([2, 1]):
            assert len(request) == 60 and request[4:8] == struct.pack("!I", 180)
            self.event("unsupported")
            server.sendto(struct.pack("!BBHI", 0, 0, 1, 1234), addr)
            return
        version, op, reserved, internal, suggested, seconds = struct.unpack("!BBHHHI", request)
        assert (version, op, reserved) == (0, 1, 0) and internal >= 2048
        external = 55621
        mapping = external, internal, addr
        if seconds == 0:
            assert suggested == 0 and self.active == mapping
            self.remove()
            return
        assert seconds == 180
        if self.lost_request is None:
            self.lost_request = (request, addr)
            self.event("lost")
            return
        if self.active:
            assert suggested == external
            self.event("renew")
        else:
            assert suggested == 0 and self.lost_request == (request, addr)
            self.event("add")
        self.install(mapping)
        for port in (internal ^ 1, internal):
            server.sendto(struct.pack("!BBHIHHI", 0, 129, 0, 1234, port, external, 30), addr)

    def pcp(self, server, request, addr):
        if self.kind == "denied" and self.lost_request:
            if request[:2] == bytes([0, 1]) or request == bytes(2):
                self.event("unwanted-fallback")
                return
        # The CPE reports a private WAN via address-only NAT-PMP. Its PCP
        # proxy can grant a mapping on the upstream public NAT.
        if request == bytes(2):
            server.sendto(struct.pack("!BBHI4s", 0, 128, 0, 1234, socket.inet_aton("100.80.1.5")), addr)
            return
        assert len(request) == 60 and request[:4] == bytes([2, 1, 0, 0])
        assert addr[0] == self.owner and request[8:24] == socket.inet_pton(socket.AF_INET6, "::ffff:" + self.owner)
        assert request[36:40] == bytes([17, 0, 0, 0])
        seconds = int.from_bytes(request[4:8], "big")
        internal = int.from_bytes(request[40:42], "big")
        nonce = request[24:36]
        external = 55620
        mapping = external, internal, nonce
        if seconds == 0:
            if self.kind in ("stale", "denied"):
                self.event("cleanup")
            else:
                assert self.active == mapping
                self.remove()
            return
        assert seconds == 180 and internal >= 2048
        if self.kind == "denied":
            self.event("denied")
            self.lost_request = (request, addr)
            server.sendto(struct.pack("!BBHII", 2, 129, 2, 0, 1234) + bytes(12) + request[24:], addr)
            server.sendto(struct.pack("!BBHI", 0, 0, 1, 1234), addr)
            return
        if self.kind == "pcp" and self.lost_request is None:
            self.lost_request = (request, addr)
            self.event("lost")
            return
        if self.kind == "pcp" and self.active is None:
            assert self.lost_request == (request, addr)
        endpoint = struct.pack("!H", external) + socket.inet_pton(socket.AF_INET6, "::ffff:" + self.wan)
        answer = struct.pack("!BBHII", 2, 129, 0, 30, 100) + bytes(12) + request[24:42] + endpoint
        # An unrelated nonce from the expected gateway cannot authorize a port.
        server.sendto(answer[:24] + bytes([nonce[0] ^ 1]) + answer[25:], addr)
        if self.kind == "stale":
            self.event("stale")
            return
        if self.active is not None:
            assert request[42:] == endpoint
            self.event("renew")
        else:
            self.event("add")
        self.install(mapping)
        server.sendto(answer, addr)

    def handle(self, action, body):
        import xml.etree.ElementTree as tree
        args = {e.tag: e.text for e in tree.fromstring(body).iter()}
        external = int(args["NewExternalPort"])
        assert args["NewProtocol"] == "UDP" and not args["NewRemoteHost"]
        assert 49152 <= external <= 62999
        if action == "GetSpecificPortMappingEntry":
            if self.active is None:
                if self.kind == "occupied":
                    self.event("occupied")
                    return ("<NewInternalClient>192.0.2.5</NewInternalClient><NewInternalPort>51000</NewInternalPort>"
                            "<NewEnabled>1</NewEnabled><NewLeaseDuration>120</NewLeaseDuration>"
                            "<NewPortMappingDescription>Other</NewPortMappingDescription>")
                return "<errorCode>714</errorCode>"
            port, internal, tag = self.active
            assert external == port
            if self.kind == "owner" and self.confirmed:
                tag = "someone-else"
                self.event("preserved")
            self.confirmed = True
            return (f"<NewInternalClient>{self.owner}</NewInternalClient><NewInternalPort>{internal}</NewInternalPort>"
                    f"<NewPortMappingDescription>{tag}</NewPortMappingDescription>"
                    "<NewLeaseDuration>180</NewLeaseDuration><NewEnabled>1</NewEnabled>")
        if action == "AddPortMapping":
            self.event("add")
            assert self.kind in ("lease", "owner") and args["NewInternalClient"] == self.owner
            assert int(args["NewLeaseDuration"]) == 180
            internal = int(args["NewInternalPort"])
            assert 2048 <= internal <= 65535
            mapping = external, internal, args["NewPortMappingDescription"]
            self.install(mapping)
        elif action == "DeletePortMapping":
            if self.kind == "owner":
                self.event("incorrect-delete")
            assert self.active and external == self.active[0]
            self.remove()
        else:
            raise RuntimeError("unknown router action")
        return f"<{action}Response/>"


def mock_router(lan, wan, kind="igd"):
    """SSDP and IGD for an isolated ID desktop."""
    import http.server

    if (not os.environ.get("DIRECTDESK_LAB_PARENT_NET")
            or str(os.stat("/proc/self/ns/net").st_ino) == os.environ["DIRECTDESK_LAB_PARENT_NET"]
            or {name for _, name in socket.if_nameindex()} != {"lo", "lan0", "wan0"}):
        raise RuntimeError("isolated router required")
    if kind in ("pcp", "stale", "pmp-lease", "denied"):
        lease = GatewayLease(lan, wan, kind)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server:
            server.bind((lan, 5351))
            while True:
                handler = lease.pmp if kind == "pmp-lease" else lease.pcp
                handler(server, *server.recvfrom(1024))
    if kind == "pmp":
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server:
            server.bind((lan, 5351))
            while True:
                request, addr = server.recvfrom(64)
                if request != b"\x00\x00":
                    raise RuntimeError("only the external address may be queried")
                answer = struct.pack("!BBHI4s", 0, 128, 0, 1234, socket.inet_aton(wan))
                server.sendto(answer, addr)
    service = "urn:schemas-upnp-org:service:WANIPConnection:1"

    lease = GatewayLease(lan, wan, kind) if kind in ("lease", "occupied", "owner") else None

    class Igd(http.server.BaseHTTPRequestHandler):
        def xml(self, body):
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            self.xml(f"<root><service><serviceType>{service}</serviceType>"
                     "<controlURL>/control</controlURL></service></root>")

        def do_POST(self):
            action = self.headers["SOAPAction"].strip('"').split("#")[-1]
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if action == "GetExternalIPAddress":
                self.xml(f"<root><NewExternalIPAddress>{wan}</NewExternalIPAddress></root>")
            elif lease:
                self.xml("<root>" + lease.handle(action, body) + "</root>")
            else:
                raise RuntimeError("unexpected router request")

        def log_message(self, *args):
            pass

    with http.server.HTTPServer((lan, 0), Igd) as server, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as ssdp:
        ssdp.bind(("", 1900))
        ssdp.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                        socket.inet_aton("239.255.255.250") + socket.inet_aton(lan))
        while True:
            for source in select.select([server, ssdp], [], [])[0]:
                if source is server:
                    server.handle_request()
                else:
                    data, peer = ssdp.recvfrom(2048)
                    if data.startswith(b"M-SEARCH "):
                        ssdp.sendto(f"HTTP/1.1 200 OK\r\nLocation: http://{lan}:{server.server_port}/device\r\n\r\n".encode(), peer)


def router_fixture(stack, background, name, lan, wan, kind="igd"):
    from pathlib import Path
    import sys
    background(stack, ["ip", "netns", "exec", "gw-" + name, sys.executable, "-c",
                       "from nat_lab import mock_router; import sys; mock_router(*sys.argv[1:])",
                       lan, wan, kind],
               dict(os.environ, PYTHONPATH=str(Path(__file__).resolve().parent)))


def block_stun(name):
    subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                   check=True, text=True, input="""
add chain ip fixture nostun
add rule ip fixture nostun udp dport 3478 drop
insert rule ip fixture forward jump nostun
""")


def no_stun_paths(stack, background, *, both, client_only=False):
    """External STUN blocked on the host or both sides, UDP peers reachable."""
    for name, lan in (("host", "198.51.100.1"), ("client", "203.0.113.1")):
        if not both and name != ("client" if client_only else "host"):
            continue
        block_stun(name)
        # Only the on-link gateway, not external STUN or peer UDP, is exempt
        # from the simulated TUN for the unicast NAT-PMP read.
        subprocess.run(["ip", "-n", name, "rule", "add", "pref", "80", "to", lan + "/32",
                        "lookup", "main"], check=True)
        router_fixture(stack, background, name, lan, GATEWAYS[name], "pmp" if both else "igd")


def campus_paths(stack, background, *, rewrite, block_stun=False):
    """The two external addresses can't hairpin. Their private uplinks can."""
    for name, lan, suffix, peer in (("host", "198.51.100.1", 1, 2), ("client", "203.0.113.1", 2, 1)):
        ns = ["ip", "netns", "exec", "gw-" + name]
        wan = f"10.77.{suffix}.5"
        other = f"10.77.{peer}.5"
        subprocess.run(ns + ["ip", "addr", "add", wan + "/16", "dev", "wan0"], check=True)
        subprocess.run(ns + ["nft", "-f", "-"], text=True, check=True, input=f'''
insert rule ip fixture translate oifname "wan0" ip daddr {other} snat to {wan}
insert rule ip fixture forward iifname "lan0" oifname "wan0" ip daddr {other} ip protocol udp accept
insert rule ip fixture forward iifname "wan0" ip saddr {other} ip protocol udp ct state established counter
''')
        if block_stun:
            subprocess.run(ns + ["nft", "insert", "rule", "ip", "fixture", "forward",
                                  "ip", "daddr", LOSSY_STUN, "udp", "dport", "3478", "drop"], check=True)
        if rewrite:
            # The outer NAT translates the port seen by STUN. The inner
            # router keeps the original port between the two campus LANs.
            subprocess.run(ns + ["nft", "-f", "-"], text=True, check=True, input=f"""
insert rule ip fixture translate oifname "wan0" ip daddr {LOSSY_STUN} udp sport < 65000 snat to {GATEWAYS[name]}:65000-65500
insert rule ip fixture translate oifname "wan0" ip daddr {LOSSY_STUN} udp sport >= 65000 snat to {GATEWAYS[name]}:64000-64500
""")
        router_fixture(stack, background, name, lan, wan)


def restrict_mappings(*, require_backup=False, cold_start=False):
    """Each router preserves ports in just one range, different at each end."""
    for name, other, low, high in (("host", "client", 16896, 32256), ("client", "host", 2048, 15872)):
        # Outside that block, STUN and peer destinations always get disjoint ports.
        # The router's normal conntrack filter still requires outbound checks.
        rules = []
        if cold_start and name == "client":
            # Only the second STUN server answers, only on the usable port block.
            rules.append(f'insert rule ip fixture forward ip daddr {WAN} udp dport 3478 drop')
            rules.append(f'insert rule ip fixture forward ip daddr {OTHER} udp sport != {low}-{high} drop')
        if require_backup and name == "client":
            # The primary STUN server works on ephemeral ports but times
            # out on the only usable block. Only the backup can map it.
            rules.append(f'insert rule ip fixture forward ip daddr {WAN} udp sport {low}-{high} drop')
        for target, ports in ((GATEWAYS[other], "65040-65530"), (LOSSY_STUN, "32600-32760"),
                              (WAN, "32600-32760"), (OTHER, "32600-32760")):
            rules.append(f'insert rule ip fixture translate oifname "wan0" ip daddr {target} '
                         f'udp sport != {low}-{high} snat to {GATEWAYS[name]}:{ports} fully-random')
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                       check=True, text=True, input="\n".join(rules) + "\n")


def split_egress():
    """Carrier rewrites the STUN flow but preserves the port on the peer route."""
    for name, wan in GATEWAYS.items():
        # The host and controller have separate uplinks. Each advertises a
        # successful binding from a translated STUN flow. Traffic between
        # carriers instead preserves the original source port at the NAT.
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                       check=True, text=True, input=f"""
insert rule ip fixture translate oifname "wan0" udp dport 3478 snat to {wan}:65025-65535 fully-random
insert rule ip fixture translate oifname "wan0" ip daddr {{ 192.0.2.10, 192.0.2.20 }} ip protocol udp snat to {wan}:2048-65024
insert rule ip fixture forward iifname "lan0" udp sport > 65024 drop
""")


def translated_blocks(*, multi_egress=False):
    """Two CGNATs. Both translate source ports even on the usable blocks."""
    for name, other, low, high in (("host", "client", 16896, 32256), ("client", "host", 2048, 15872)):
        # The primary STUN route at the client leaves via a different mapping.
        # Only its second STUN route has the same mapping as the peer. Outside
        # a single low block, STUN and peer allocations are always disjoint.
        server = LOSSY_STUN if name == "host" or multi_egress else OTHER
        peer = GATEWAYS[other]
        wan = GATEWAYS[name]
        subprocess.run(["ip", "netns", "exec", "gw-" + name, "nft", "-f", "-"],
                       check=True, text=True, input=f"""
insert rule ip fixture translate oifname "wan0" udp dport 3478 snat to {wan}:32700-32760 fully-random
insert rule ip fixture translate oifname "wan0" ip daddr {peer} ip protocol udp snat to {wan}:65100-65500 fully-random
insert rule ip fixture translate oifname "wan0" ip daddr {{ {server}, {peer} }} udp sport {low}-{high} snat to {wan}:49001
""")


    if multi_egress:
        # The first two responders both see the same unusable gateway.
        # Only the third observes the carrier used for the peer.
        gateway = ["ip", "netns", "exec", "gw-client"]
        subprocess.run(gateway + ["ip", "addr", "add", f"{ALT_EGRESS}/24", "dev", "wan0"], check=True)
        subprocess.run(gateway + ["nft", "-f", "-"], check=True, text=True, input=f"""
insert rule ip fixture translate oifname "wan0" ip daddr {{ {WAN}, {OTHER} }} udp dport 3478 snat to {ALT_EGRESS}:32700-32760 fully-random
""")


def peer_packets(*, ipv6=False, campus=False, tcp=False, outbound=False):
    counts = []
    for name in GATEWAYS:
        chain_name = "direct" if outbound else "forward"
        ns, chain = (name, ["inet", "lab", "input"]) if ipv6 else ("gw-" + name, ["ip", "fixture", chain_name])
        raw = subprocess.check_output(["ip", "netns", "exec", ns, "nft", "-j", "list", "chain", *chain])
        rules = [item["rule"] for item in json.loads(raw)["nftables"] if "rule" in item]
        count, = [expr["counter"]["packets"] for rule in rules
                  if ("10.77." in json.dumps(rule)) == campus and ('"tcp"' in json.dumps(rule)) == tcp
                  for expr in rule["expr"] if "counter" in expr]
        counts.append(count)
    return counts


def peer_udp_packets(*, ipv6=False, campus=False):
    return peer_packets(ipv6=ipv6, campus=campus)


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
    allow_peer_traffic()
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
