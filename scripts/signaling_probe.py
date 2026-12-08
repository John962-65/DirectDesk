"""Real EasyTier admission controls and a two-runner public UDP probe. Emit booleans only."""
import argparse
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import time
from urllib.parse import urlsplit

from spike_node import LO, VIP_A, VIP_B, free_port, identity, lab, until
from transport_probe import probe, receive


def connected(node):
    return any(c["status"] == 0 for c in node.cli("connector", "list") or [])


def controls(bins):
    for server_private, same_identity, expected in (
        (False, False, True), (True, True, True), (True, False, False),
    ):
        with lab() as start:
            server_id = identity()
            server = start(bins, server_id, VIP_B, "m0-seed", private=server_private,
                           extra_flags={"relay_network_whitelist": "*" if not server_private else ""})
            seed = next(s for s in server.ready()["listeners"] if s.startswith("tcp://"))
            for private in (True, False):
                node = start(bins, server_id if same_identity else identity(), VIP_A, "m0-client",
                             peer=seed, private=private)
                if expected:
                    until("authenticated connector", lambda: connected(node))
                else:
                    for _ in range(6):
                        if connected(node):
                            raise RuntimeError("foreign identity accepted by private seed")
                        time.sleep(0.8)
                print(json.dumps(dict(server_private=server_private, same_identity=same_identity,
                                      client_private=private, admitted=expected)), flush=True)
                node.close()


def relay_only_controls(bins):
    with lab() as start, socket.socket() as backend:
        network = identity()
        relay = start(bins, network, "192.0.2.203", "m0-private-relay")
        seed = next(s for s in relay.ready()["listeners"] if s.startswith("tcp://"))
        backend.bind((LO, 0))
        backend.listen(2)
        offline = {"disable_p2p": True}
        b = start(bins, network, VIP_B, "m0-receiver", peer=seed, extra_flags=offline)
        b.cli("whitelist", "set-tcp", str(backend.getsockname()[1]), mutate=True)
        for only_direct in (True, False):
            a = start(bins, network, VIP_A, "m0-sender", peer=seed,
                      p2p_only=only_direct, extra_flags=offline)
            route = until("relay-only route", lambda: a.peer_named(b.hostname))
            if not route["cost"].lower().startswith("relay"):
                raise RuntimeError("fixture did not establish the relay-only topology")
            probe(a, "tcp", backend, not only_direct)
            print(json.dumps(dict(relay_only=True, p2p_only=only_direct, echo=not only_direct)))
            a.close()


def public_endpoint(uri):
    u = urlsplit(uri)
    if (u.scheme not in ("tcp", "udp", "ws", "wss") or not u.hostname or
            not re.fullmatch(r"[a-zA-Z0-9.-]+", u.hostname) or u.username or u.password or
            u.query or u.fragment or not u.port or "." not in u.hostname):
        raise ValueError("provide a published shared-node DNS endpoint")
    try:
        ipaddress.ip_address(u.hostname)
    except ValueError:
        return uri
    raise ValueError("use the public directory's hostname")


def keys(private_dir, role):
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
    from cryptography.hazmat.primitives import serialization as ser
    key = X25519PrivateKey.generate()
    path = private_dir / "private"
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as out:
        out.write(key.private_bytes(ser.Encoding.Raw, ser.PrivateFormat.Raw, ser.NoEncryption()))
    (private_dir / ("pub-" + role)).write_bytes(key.public_key().public_bytes(ser.Encoding.Raw, ser.PublicFormat.Raw))


def rendezvous(private_dir, role):
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
    from cryptography.hazmat.primitives.kdf.hkdf import HKDF
    from cryptography.hazmat.primitives import hashes
    other = "b" if role == "a" else "a"
    repo, run = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_RUN_ID"]
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    other_key = private_dir / ("pub-" + other)
    name = f"m0-public-{other}-{attempt}"
    def fetch():
        p = subprocess.run(["gh", "run", "download", run, "-R", repo, "-n", name, "-D", str(private_dir)],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
        if p.returncode == 0:
            return other_key.read_bytes()
        time.sleep(3)
    public = until("other runner's ephemeral public key", fetch, 180)
    path = private_dir / "private"
    private = X25519PrivateKey.from_private_bytes(path.read_bytes())
    path.unlink()
    shared = private.exchange(X25519PublicKey.from_public_bytes(public))
    return HKDF(algorithm=hashes.SHA256(), length=32, salt=f"{repo}/{run}/{attempt}".encode(),
                info=b"DirectDesk M0 test only").derive(shared)


def punched_udp(node, peer_id):
    for row in node.cli("-v", "peer") or []:
        p = row.get("peer") or {}
        if str(p.get("peer_id")) != str(peer_id) or p.get("directly_connected_conns"):
            continue
        for conn in p.get("conns", []):
            t = conn.get("tunnel") or {}
            if t.get("tunnel_type") != "udp" or conn.get("is_closed"):
                continue
            url = (t.get("resolved_remote_addr") or t.get("remote_addr") or {}).get("url", "")
            try:
                if ipaddress.ip_address(urlsplit(url).hostname).is_global:
                    return True
            except (ValueError, TypeError):
                pass
    return False


def pair(bins, uri, role, private, shared):
    host = "m0-" + role
    other = "m0-b" if role == "a" else "m0-a"
    key = hashlib.sha256(shared + bytes([private])).hexdigest()
    network = ("m0-" + hashlib.sha256(key.encode()).hexdigest()[:24], key)
    result = dict(client_private=private, shared_handshake=False, route=False, public_punched_udp=False, echo=False)
    with lab() as start, socket.socket() as backend:
        node = start(bins, network, VIP_A if role == "a" else VIP_B, host, peer=uri,
                     private=private, p2p_only=True, online=True)
        # Separate rounds also work while the previous loopback connection is in TIME_WAIT.
        service = 42337 if private else 42338
        if role == "b":
            backend.bind((LO, service))
            backend.listen(1)
            node.cli("whitelist", "set-tcp", str(service), mutate=True)
        until("shared-node handshake", lambda: connected(node), 45)
        result["shared_handshake"] = True
        remote = until("authenticated peer via shared signaling", lambda: node.peer_named(other), 80)
        result["route"] = True
        def udp_path():
            view = node.peer_named(other) or {}
            return (view.get("cost", "").lower() == "p2p" and "udp" in view.get("tunnel_proto", "").lower()
                    and punched_udp(node, remote["id"]))
        try:
            until("public hole-punched UDP path", udp_path, 90)
        except RuntimeError:
            return result
        result["public_punched_udp"] = True
        result["udp_nat_type"] = (node.ready().get("stun_info") or {}).get("udp_nat_type")
        if role == "b":
            backend.settimeout(30)
            with backend.accept()[0] as incoming:
                incoming.settimeout(10)
                incoming.sendall(receive(incoming, 32))
                if receive(incoming, 1) != b"Y":
                    raise RuntimeError("missing remote echo acknowledgement")
        else:
            local = free_port()
            node.cli("port-forward", "add", "tcp", f"{LO}:{local}", f"{VIP_B}:{service}", mutate=True)
            with socket.create_connection((LO, local), 8) as client:
                client.settimeout(15)
                challenge = secrets.token_bytes(32)
                client.sendall(challenge)
                if receive(client, len(challenge)) != challenge:
                    raise RuntimeError("remote echo mismatch")
                client.sendall(b"Y")
                # Receiver owns teardown after observing the acknowledgement.
                client.shutdown(socket.SHUT_WR)
                client.recv(1)
        result["echo"] = True
        return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["controls", "keys", "pair"])
    parser.add_argument("--bins")
    parser.add_argument("--role", choices=["a", "b"])
    args = parser.parse_args()
    if args.mode == "controls":
        controls(args.bins)
        return relay_only_controls(args.bins)
    private_dir = Path(os.environ["M0_PRIVATE_DIR"])
    if args.mode == "keys":
        return keys(private_dir, args.role)
    shared = rendezvous(private_dir, args.role)
    ok = True
    for private in (True, False):
        try:
            result = pair(args.bins, public_endpoint(os.environ["M0_PUBLIC_PEER"]), args.role, private, shared)
        except (RuntimeError, OSError) as err:
            # CLI and sockets can carry identifying addresses; only emit a category.
            result = dict(client_private=private, error=type(err).__name__, errno=getattr(err, "errno", None))
        print(json.dumps(result), flush=True)
        ok &= result.get("echo", False)
    if not ok:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
