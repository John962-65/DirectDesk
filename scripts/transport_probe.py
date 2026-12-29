"""Run real TCP/UDP ACL controls and two TCP echo rounds over the same smoltcp instance."""
import argparse
import secrets
import socket
from spike_node import LO, VIP_A, VIP_B, free_port, identity, lab, until


def check(rule, reason):
    if not rule:
        raise RuntimeError(reason)


def acl(node, tcp, udp):
    expected = {"tcp_ports": [str(tcp)], "udp_ports": [str(udp)]}
    check(node.cli("whitelist", "show") == expected, "unexpected ACL readback")


def verify_anchor(node):
    rules = node.cli("port-forward", "list")["cfgs"]
    check(len(rules) == 1, "expected only the internal anchor")
    anchor = rules[0]
    check(anchor["socket_type"] == 0, "invalid anchor protocol")
    for key in ("bind_addr", "dst_addr"):
        check(anchor[key] == {"ip": {"Ipv4": {"addr": 0x7f000001}}, "port": 0},
              "invalid loopback anchor")


def receive(sock, size):
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        if not chunk:
            raise RuntimeError("incomplete echo")
        data.extend(chunk)
    return bytes(data)


def probe(sender, proto, backend, allowed, previous_port=None):
    # A free TCP port can already belong to a UDP listener on the same runner.
    local_port = free_port(backend.type)
    while local_port == previous_port:
        local_port = free_port(backend.type)
    bind = f"{LO}:{local_port}"
    dst = f"{VIP_B}:{backend.getsockname()[1]}"
    sender.cli("port-forward", "add", proto, bind, dst, mutate=True)
    try:
        payload = secrets.token_bytes(24)
        with socket.socket(type=backend.type) as client:
            client.settimeout(4)
            backend.settimeout(5 if allowed else 1.5)
            client.connect((LO, local_port))
            client.sendall(payload)
            try:
                if proto == "tcp":
                    remote, _ = backend.accept()
                    with remote:
                        remote.settimeout(4)
                        check(allowed, "ACL allowed TCP delivery")
                        data = receive(remote, len(payload))
                        remote.sendall(data)
                else:
                    data, source = backend.recvfrom(4096)
                    check(allowed, "ACL allowed UDP delivery")
                    backend.sendto(data, source)
            except socket.timeout:
                if allowed:
                    raise RuntimeError("allowed echo never reached backend") from None
                return local_port
            check(data == payload and receive(client, len(payload)) == payload, "echo did not match")
        return local_port
    finally:
        sender.cli("port-forward", "remove", proto, bind, dst, mutate=True)
        verify_anchor(sender)


def main(binary_dir):
    net = identity()
    with lab() as start, socket.socket() as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp:
        tcp.bind((LO, 0))
        tcp.listen()
        udp.bind((LO, 0))
        b = start(binary_dir, net, VIP_B, "m0-receiver")
        seed = next(url for url in b.ready()["listeners"] if url.startswith(f"tcp://{LO}:"))
        a = start(binary_dir, net, VIP_A, "m0-sender", peer=seed)
        until("peer route", lambda: a.peer_named(b.hostname))
        until("reverse route", lambda: b.peer_named(a.hostname))
        initial_id = a.ready()["peer_id"]
        acl(b, 0, 0)
        for protocol, backend in (("tcp", tcp), ("udp", udp)):
            probe(a, protocol, backend, False)
        b.cli("whitelist", "set-tcp", str(tcp.getsockname()[1]), mutate=True)
        b.cli("whitelist", "set-udp", str(udp.getsockname()[1]), mutate=True)
        acl(b, tcp.getsockname()[1], udp.getsockname()[1])
        first_port = probe(a, "tcp", tcp, True)
        probe(a, "tcp", tcp, True, previous_port=first_port)
        probe(a, "udp", udp, True)
        b.cli("whitelist", "set-tcp", "0", mutate=True)
        b.cli("whitelist", "set-udp", "0", mutate=True)
        acl(b, 0, 0)
        for protocol, backend in (("tcp", tcp), ("udp", udp)):
            probe(a, protocol, backend, False)
        check(a.ready()["peer_id"] == initial_id, "sidecar restarted during regression")
    print("PASS: TCP echo x2 with zero user forwards between rounds; same instance; "
          "anchor only; TCP/UDP sentinel denied before and after allowed echo")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary_dir")
    main(parser.parse_args().binary_dir)
