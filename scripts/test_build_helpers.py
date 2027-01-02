"""Offline regression tests for the release bundle and codec checks."""
from concurrent.futures import ThreadPoolExecutor
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import tempfile
from threading import Barrier
import unittest
from unittest.mock import Mock, patch
from xml.etree import ElementTree as ET
import zipfile

import build_backend
import configure_id_msi
import package_linux
import package_windows
import spike_node
import stage_sidecar
import test_guest_msi
import transport_probe


@unittest.skipUnless(os.name == "posix", "X11 desktop fixture")
class WindowSearchTests(unittest.TestCase):
    def test_only_stale_x11_snapshots_retry(self):
        import desktop_e2e

        stale = Mock(returncode=1, stderr=b"BadWindow", stdout=b"33\n")
        both = Mock(returncode=0, stderr=b"", stdout=b"33\n77\n")
        empty = Mock(returncode=1, stderr=b"", stdout=b"")
        with patch.object(desktop_e2e.subprocess, "run", side_effect=[stale, both, empty]) as search:
            self.assertEqual(desktop_e2e.visible_windows(42), ["33", "77"])
            self.assertEqual(desktop_e2e.visible_windows(42), [])
            self.assertEqual(search.call_count, 3)
        with patch.object(desktop_e2e.subprocess, "run", return_value=stale) as search:
            with self.assertRaisesRegex(RuntimeError, "window tree"):
                desktop_e2e.visible_windows(42)
            self.assertEqual(search.call_count, 3)
        with patch.object(desktop_e2e.subprocess, "run", return_value=Mock(returncode=1, stderr=b"BadAccess")) as search:
            with self.assertRaisesRegex(RuntimeError, "window search"):
                desktop_e2e.visible_windows(42)
            search.assert_called_once()


class TransportProbeTests(unittest.TestCase):
    def test_forward_port_matches_backend_protocol_including_reselection(self):
        class StopAfterSelection(Exception):
            pass

        for protocol, kind in (("tcp", socket.SOCK_STREAM), ("udp", socket.SOCK_DGRAM)):
            with self.subTest(protocol=protocol), patch.object(socket, "socket") as create:
                create.return_value.__enter__.return_value.getsockname.side_effect = [
                    (spike_node.LO, 40000), (spike_node.LO, 40001)]
                backend = Mock(type=kind)
                backend.getsockname.return_value = (spike_node.LO, 40002)
                sender = Mock()
                sender.cli.side_effect = StopAfterSelection
                with self.assertRaises(StopAfterSelection):
                    transport_probe.probe(sender, protocol, backend, True, previous_port=40000)
                self.assertEqual([call.kwargs["type"] for call in create.call_args_list], [kind, kind])
                sender.cli.assert_called_once_with("port-forward", "add", protocol,
                                                   f"{spike_node.LO}:40001", f"{spike_node.VIP_B}:40002",
                                                   mutate=True)

    def test_rpc_failure_reports_only_operation_and_exit_status(self):
        node = spike_node.Node(".", ".", None, spike_node.VIP_A, "fixture")
        node.process = Mock()
        node.process.poll.return_value = None
        with patch.object(spike_node.subprocess, "run", return_value=Mock(returncode=1, stderr=b"details")):
            with self.assertRaises(RuntimeError) as error:
                node.cli("port-forward", "add", "udp", "bind", "destination", mutate=True)
        self.assertEqual(str(error.exception), "instance-scoped CLI mutation failed for port-forward add udp (exit 1)")


class WindowsInstallState(unittest.TestCase):
    def test_profile_only_accepts_an_id_server_and_its_public_key(self):
        profile = {"server": "id.example.org:22116", "key": base64.b64encode(bytes(range(32))).decode()}
        self.assertEqual(json.loads(configure_id_msi.profile_text(json.dumps(profile))), profile)
        for relay in ("relay.example.org:8443", "192.0.2.7:65535", "[2001:db8::4]:1234"):
            payload = {**profile, "relay": relay}
            self.assertEqual(json.loads(configure_id_msi.profile_text(json.dumps(payload))), payload)
        for extra in ({"relay": None}, {"relay": "[INSTALLDIR]:80"}, {"relay": "bad.example:0"},
                      {"relay": "https://relay.example:123"}, {"password": "test"}, {"server": "name@example.org:22"}, {"server": "id.example.org:65535"},
                      {"server": "x.example.org:99\\n"}, {"server": "[HOST]:1234"},
                      {"key": base64.b64encode(bytes(range(64))).decode()}, {"key": 11}):
            with self.subTest(fields=list(extra)), self.assertRaises(ValueError):
                configure_id_msi.profile_text(json.dumps({**profile, **extra}))

    def test_guest_relay_pool_matches_desktop_and_survives_msi_formatting(self):
        def settings(relay):
            profile = {"server": "id.example.org:22116", "key": base64.b64encode(bytes(range(32))).decode(),
                       "relay": relay}
            return configure_id_msi.registry_settings(json.dumps(profile))

        nodes = [f"relay{i}.invalid:8443" for i in range(5)] + ["[2001:db8::4]:1234"]
        value = settings("， ".join(nodes) + ",RELAY1.invalid:8443")
        self.assertNotIn("[", value)
        self.assertEqual(json.loads(value)["relay"], ",".join(nodes))
        overlong = ",".join(f"{'a' * 60}.{'b' * 60}.{'c' * 60}.{i}.invalid:80" for i in range(6))
        for invalid in (",".join(nodes + ["extra.invalid:80"]), "a.invalid:80,", "a.invalid:80,bad",
                        "[fe80::1%1]:1234", "a.invalid:80,[INSTALLDIR]:80", overlong):
            with self.subTest(relay=invalid), self.assertRaises(ValueError):
                settings(invalid)

    def test_registry_order_uses_numeric_string_ids(self):
        # The rc.6 installer reuses ID 3 after keys 589 and 593. FileCost
        # rejects the appended row with error 2211 even if the text exports match.
        for keys, width, order in [
            ([589, 593, 3], 2, [2, 0, 1]),
            ([3, 589, 593], 2, [0, 1, 2]),
            ([255, 256, 65537, 5], 3, [3, 0, 1, 2]),
        ]:
            with self.subTest(width=width, keys=keys):
                ids = b"".join(key.to_bytes(width, "little") for key in keys)
                stream = ids + bytes((4 * width + 2) * len(keys))
                self.assertEqual(configure_id_msi.registry_order(stream, len(keys)), order)

    def test_registry_order_rejects_invalid_keys_and_layout(self):
        for data in [b"", bytes(24), b"\x05\x00\x05\x00" + bytes(20), bytes(23)]:
            with self.assertRaises(ValueError):
                configure_id_msi.registry_order(data, 2)

    def test_guest_stage_cleanup_survives_failed_upgrade_checks(self):
        actions = []

        def install(action, package, *props):
            actions.append((action, package.name))

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with patch.object(test_guest_msi, "os") as system, \
                    patch.object(test_guest_msi, "msiexec", side_effect=install), \
                    patch.object(test_guest_msi, "require_empty"), \
                    patch.object(test_guest_msi, "require_installed") as check:
                system.name = "nt"
                test_guest_msi.run_stage(root, "install")
                check.side_effect = [None, RuntimeError("directory check")]
                with self.assertRaisesRegex(RuntimeError, "directory check"):
                    test_guest_msi.run_stage(root, "upgrade")
                test_guest_msi.run_stage(root, "uninstall")
                self.assertEqual(actions, [("/i", "guest-0.msi"), ("/i", "guest-1.msi"), ("/x", "guest-1.msi")])
                self.assertFalse((root / ".installed-msi").exists())

    def test_installer_timeout_reports_action_without_registry_contents(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "test.log"
            log.write_text("Action start 12:31:02: StartServices.\nProperty(S): IdDirectory = private-data\n",
                           encoding="utf-16")
            message = str(test_guest_msi.installer_failure(log, "/i", "timed out"))
            self.assertIn("StartServices", message)
            self.assertNotIn("private-data", message)

    def test_install_stamp_matches_native_library(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "version.rs"
            source.write_text('pub const BUILD_DATE: &str = "2026-05-21 16:32";\n')
            payload = root / "payload"
            payload.mkdir()
            (payload / "DirectDesk.exe").touch()
            xml = root / "files.wxs"
            package_windows.harvest(payload, xml, package_windows.build_date(source))
            registry = ET.parse(xml).findall(".//{*}RegistryValue")
            self.assertEqual({r.get("Name"): r.get("Value") for r in registry},
                             {"InstallLocation": "[INSTALLDIR]", "BuildDate": "2026-05-21 16:32"})
            for row in registry:
                self.assertEqual(row.get("Root"), "HKLM")
                self.assertEqual(row.get("Key"), r"Software\DirectDesk\InstallState\DirectDesk")
            source.write_text("missing")
            with self.assertRaises(ValueError):
                package_windows.build_date(source)


@unittest.skipUnless(os.name == "posix", "POSIX package modes")
class LinuxPermissions(unittest.TestCase):
    def test_private_builder_does_not_block_installed_users_or_chmod_link_targets(self):
        with tempfile.TemporaryDirectory() as tmp:
            private = Path(tmp) / "private"
            private.touch(mode=0o600)
            root = Path(tmp) / "payload"
            assets = root / "data"
            assets.mkdir(parents=True, mode=0o700)
            (assets / "blob").touch(mode=0o600)
            (root / "directdesk").touch(mode=0o700)
            (root / "link").symlink_to(private)
            package_linux.package_modes(root)
            for item in (root, assets, root / "directdesk"):
                self.assertEqual(item.stat().st_mode & 0o777, 0o755)
            self.assertEqual((assets / "blob").stat().st_mode & 0o777, 0o644)
            self.assertEqual(private.stat().st_mode & 0o777, 0o600)


class StageSidecarTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name)
        self.bundle = self.root / "bundle"
        self.destination = self.bundle / "sidecar"
        self.destination.mkdir(parents=True)
        self.files = {"easytier-core": b"core", "easytier-cli": b"cli"}
        self.old = {name: b"old-" + content for name, content in self.files.items()}
        for name, content in self.old.items():
            (self.destination / name).write_bytes(content)
        self.archive = self.root / "fixture.zip"
        self.pins = {"files": {name: hashlib.sha256(data).hexdigest()
                               for name, data in self.files.items()}}
        vendor = patch.object(stage_sidecar, "VENDOR", self.root)
        vendor.start()
        self.addCleanup(vendor.stop)

    def make_archive(self, prefix="", omit=None):
        with zipfile.ZipFile(self.archive, "w") as zipped:
            for name, data in self.files.items():
                if name != omit:
                    zipped.writestr(prefix + name, data)
        self.pins["sha256"] = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        if prefix:
            self.pins["directory"] = prefix.rstrip("/")
        else:
            self.pins["archive"] = self.archive.name
        (self.root / "pins.json").write_text(json.dumps({"test": self.pins}))

    def stage(self):
        stage_sidecar.stage(self.destination, "test", work_dir=self.root)

    def assert_installed(self, expected):
        self.assertEqual(list(self.bundle.iterdir()), [self.destination])
        self.assertEqual({p.name: p.read_bytes() for p in self.destination.iterdir()}, expected)
        self.assertEqual({p.name for p in self.root.iterdir()}, {"bundle", "fixture.zip", "pins.json"})

    def test_verify_pair_and_reuse_without_download(self):
        self.make_archive("release/")

        def download(command, check):
            output = Path(command[command.index("-o") + 1])
            self.assertTrue(check)
            self.assertNotIn(self.bundle, output.parents)
            shutil.copyfile(self.archive, output)
            self.assertEqual({p.name for p in self.destination.iterdir()}, set(self.old))

        with patch("stage_sidecar.subprocess.run", side_effect=download) as curl:
            self.stage()
            self.stage()
            curl.assert_called_once()
        self.assert_installed(self.files)

    def test_rebuilding_an_empty_bundle_verifies_cache_before_reuse(self):
        self.make_archive()
        cache = self.root / "cache"
        with patch("stage_sidecar.extract", wraps=stage_sidecar.extract) as extract:
            for _ in range(2):
                shutil.rmtree(self.bundle)
                stage_sidecar.stage(self.destination, "test", work_dir=self.root, cache_dir=cache)
            extract.assert_called_once()
            (cache / "test/easytier-core").write_bytes(b"damaged")
            shutil.rmtree(self.bundle)
            stage_sidecar.stage(self.destination, "test", work_dir=self.root, cache_dir=cache)
            self.assertEqual(extract.call_count, 2)
        shutil.rmtree(cache)
        self.assert_installed(self.files)

    def test_cached_bytes_are_checked_again_before_publication(self):
        self.make_archive()
        cache = self.root / "cache"
        stage_sidecar.stage(cache / "test", "test")
        original = stage_sidecar.installed

        def change_after_check(directory, files):
            valid = original(directory, files)
            if directory == cache / "test":
                (directory / "easytier-cli").write_bytes(b"changed")
            return valid

        with patch("stage_sidecar.installed", side_effect=change_after_check):
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                stage_sidecar.stage(self.destination, "test", cache_dir=cache)
        shutil.rmtree(cache)
        self.assert_installed(self.old)

    @unittest.skipIf(os.name == "nt", "POSIX install modes")
    def test_install_modes_do_not_depend_on_the_build_umask(self):
        self.make_archive()
        original_mask = os.umask(0o077)
        try:
            stage_sidecar.stage(self.destination, "test", cache_dir=self.root / "cache")
        finally:
            os.umask(original_mask)
        for path in [self.destination, *self.destination.iterdir()]:
            self.assertEqual(path.stat().st_mode & 0o777, 0o755)

    def test_bad_second_digest_keeps_previous_pair(self):
        self.pins["files"]["easytier-cli"] = "0" * 64
        self.make_archive()
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            self.stage()
        self.assert_installed(self.old)

    def test_missing_member_keeps_previous_pair(self):
        self.make_archive(omit="easytier-cli")
        with self.assertRaisesRegex(ValueError, "missing easytier-cli"):
            self.stage()
        self.assert_installed(self.old)

    def test_interrupted_publication_restores_both_files(self):
        self.make_archive()
        replace = os.replace

        def interrupt(source, destination):
            if source.name == "verified":
                raise KeyboardInterrupt()
            replace(source, destination)

        with patch("stage_sidecar.os.replace", side_effect=interrupt):
            with self.assertRaises(KeyboardInterrupt):
                self.stage()
        self.assert_installed(self.old)

    def test_concurrent_first_install_accepts_only_the_verified_winner(self):
        self.make_archive()
        shutil.rmtree(self.destination)
        both_verified = Barrier(2, timeout=5)
        replace = os.replace

        def publish(source, destination):
            if source.name == "verified":
                both_verified.wait()
            replace(source, destination)

        with patch("stage_sidecar.os.replace", side_effect=publish), ThreadPoolExecutor(2) as pool:
            builds = [pool.submit(self.stage) for _ in range(2)]
            for build in builds:
                build.result()
        self.assert_installed(self.files)

    def test_other_builds_are_never_cleaned_by_prefix(self):
        self.make_archive()
        other = self.destination / ".directlink-sidecar-active"
        other.mkdir()
        with self.assertRaisesRegex(ValueError, "Unexpected sidecar"):
            self.stage()
        self.assertTrue(other.is_dir())
        other.rmdir()
        self.assert_installed(self.old)


class LinuxLinkTests(unittest.TestCase):
    def test_vendored_dbus_must_be_private(self):
        binary = Path("directdesk")
        with patch("subprocess.check_output") as nm:
            for name in ("dbus_message_unref", "_dbus_mutex_lock"):
                nm.return_value = f"01234567 T {name}\n"
                with self.assertRaisesRegex(RuntimeError, "D-Bus"):
                    build_backend.check_linux_dbus(binary)
            nm.return_value = "01234567 T other_symbol\n"
            build_backend.check_linux_dbus(binary)
            nm.assert_called_with(["nm", "-D", "--defined-only", binary], text=True)


class CodecGateTests(unittest.TestCase):
    def test_missing_vaapi_stops_build(self):
        required = build_backend.REQUIRED_LINUX_CODEC_SYMBOLS
        missing = "ff_hevc_vaapi_hwaccel"
        output = "\n".join(f"00000000 D {s}" for s in required if s != missing)
        with patch.dict(os.environ, VCPKG_ROOT="fixture"), patch("subprocess.check_output") as nm:
            nm.return_value = output
            with self.assertRaisesRegex(RuntimeError, missing):
                build_backend.check_linux_codecs()
            nm.return_value += f"\n00000000 D {missing}\n"
            build_backend.check_linux_codecs()
            nm.assert_called_with(["nm", "-g", "--defined-only",
                                   Path("fixture/installed/x64-linux/lib/libavcodec.a")], text=True)

    def test_native_build_loads_engine_target_flags(self):
        # Stop at the first Cargo invocation, before reading any build output.
        with patch("sys.platform", "win32"), patch("subprocess.check_output", return_value="0" * 40), \
                patch("subprocess.run", side_effect=InterruptedError) as cargo:
            with self.assertRaises(InterruptedError):
                build_backend.build_bundle()
        self.assertEqual(cargo.call_args.args[0][:2], ["cargo", "build"])
        self.assertEqual(cargo.call_args.kwargs["cwd"], build_backend.DESKTOP)

    def test_desktop_uses_native_session_engine_and_checks_linux_codecs(self):
        for system, machine in [("linux", "x86_64"), ("darwin", "x86_64"),
                                ("darwin", "arm64"), ("win32", "AMD64")]:
            with self.subTest(system=system, machine=machine), \
                    patch("sys.platform", system), patch("platform.machine", return_value=machine), \
                    patch("sys.argv", ["build_backend.py"]), patch("build_backend.check_linux_codecs") as check, \
                    patch("build_backend.build_bundle") as build:
                build_backend.main()
                self.assertEqual(check.call_count, int(system == "linux"))
                self.assertEqual(build_backend.FEATURES, "native,hwcodec")
                build.assert_called_once_with()


if __name__ == "__main__":
    unittest.main()
