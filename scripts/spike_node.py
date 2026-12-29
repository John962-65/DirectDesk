"""Isolated EasyTier processes for M0. RPC output and generated credentials stay private."""
import contextlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
import uuid

LO = "127.0.0.1"
# RFC 5737 examples are only assigned inside the user-space stack.
VIP_A = "192.0.2.201"
VIP_B = "192.0.2.202"
ANCHOR = dict(proto="tcp", bind_addr=LO + ":0", dst_addr=LO + ":0")


def free_port(sock_type=socket.SOCK_STREAM):
    with socket.socket(type=sock_type) as sock:
        sock.bind((LO, 0))
        return sock.getsockname()[1]


def until(label, read, timeout=20):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = read()
        if result:
            return result
        time.sleep(.25)
    raise RuntimeError(f"timed out waiting for {label}")


def identity():
    return "m0-" + uuid.uuid4().hex, secrets.token_hex(32)


class Node:
    def __init__(self, directory, binary_dir, network, vip, hostname, *, peer=None,
                 private=True, online=False, p2p_only=False, listen=None, extra_flags=None):
        self.directory = Path(directory)
        self.bin = Path(binary_dir).resolve()
        self.rpc = f"{LO}:{free_port()}"
        self.inst = str(uuid.uuid4())
        self.network = network
        self.hostname = hostname
        self.config = {
            "instance_id": self.inst, "instance_name": hostname, "hostname": hostname,
            "ipv4": vip + "/24", "dhcp": False,
            "listeners": [listen or f"tcp://{LO}:0"],
            "tcp_whitelist": ["0"], "udp_whitelist": ["0"],
        }
        if not online:
            self.config.update(stun_servers=[], stun_servers_v6=[])
        self.peer = peer
        self.flags = dict(no_tun=True, use_smoltcp=True, bind_device=False, private_mode=private,
                          enable_encryption=True, encryption_algorithm="aes-gcm",
                          enable_ipv6=False, disable_upnp=True, disable_tcp_hole_punching=True,
                          disable_udp_hole_punching=not online, p2p_only=p2p_only,
                          relay_network_whitelist="", relay_all_peer_rpc=False)
        self.flags.update(extra_flags or {})

    def executable(self, what):
        return self.bin / ("easytier-" + what + (".exe" if os.name == "nt" else ""))

    def start(self):
        self.directory.mkdir(mode=0o700)
        if os.name == "nt":
            account = subprocess.check_output(["whoami"], text=True).strip()
            subprocess.run(["icacls", str(self.directory), "/inheritance:r", "/grant:r",
                            f"{account}:(OI)(CI)F"], check=True, stdout=subprocess.DEVNULL)
        lines = [f"{k} = {json.dumps(v)}" for k, v in self.config.items()]
        lines += ["[[port_forward]]"] + [f"{k} = {json.dumps(v)}" for k, v in ANCHOR.items()]
        if self.peer:
            lines += ["[[peer]]", "uri = " + json.dumps(self.peer)]
        name, key = self.network
        lines += ["[network_identity]", "network_name = " + json.dumps(name),
                  "network_secret = " + json.dumps(key), "[flags]"]
        lines.extend(f"{k} = {json.dumps(v)}" for k, v in self.flags.items())
        path = self.directory / "instance.toml"
        with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as cfg:
            cfg.write("\n".join(lines) + "\n")
        self.process = subprocess.Popen([self.executable("core"), "-c", path, "-r", self.rpc,
                                         "--machine-id", self.inst], cwd=self.directory,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                        stdin=subprocess.DEVNULL)
        return self

    def close(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()

    def cli(self, *args, mutate=False):
        if self.process.poll() is not None:
            raise RuntimeError("owned sidecar exited before RPC")
        command = [self.executable("cli"), "-p", self.rpc, "-i", self.inst, "-o", "json", *args]
        proc = subprocess.run(command, cwd=self.directory, capture_output=True, timeout=8)
        if proc.returncode:
            if mutate:
                # Keep command arguments and sidecar diagnostics out of public CI logs.
                op = args[:3] if args[0] == "port-forward" else args[:2]
                raise RuntimeError(f"instance-scoped CLI mutation failed for {' '.join(op)} "
                                   f"(exit {proc.returncode})")
            return None
        if mutate:
            return True
        try:
            return json.loads(proc.stdout)
        except ValueError:
            return None

    def ready(self):
        return until("owned instance RPC", lambda: self.cli("node"))

    def peer_named(self, name):
        return next((p for p in self.cli("peer") or [] if p["hostname"] == name), None)


@contextlib.contextmanager
def lab():
    root = "/dev/shm" if os.name == "posix" and os.path.isdir("/dev/shm") else None
    with tempfile.TemporaryDirectory(prefix="directdesk-m0-", dir=root) as tmp, contextlib.ExitStack() as stack:
        def start(binary_dir, network, vip, name, **kwargs):
            node = Node(Path(tmp) / uuid.uuid4().hex, binary_dir, network, vip, name, **kwargs).start()
            stack.callback(node.close)
            node.ready()
            return node
        yield start
