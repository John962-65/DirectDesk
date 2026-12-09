# ADR-003 DirectDesk M2 embedded runtime

## Decision

DirectDesk embeds the DirectLink facade from the immutable `core-v0.2.0` revision
`be56eb8113f421365843c9314fe7324ab55dc128`. RustDesk 1.5.4 remains a detached
submodule at commit `244a2dc3e66453747902824b618f5a73dfd17d80`. The workspace and
all three desktop jobs use Rust 1.89.0, and the lockfile records `uuid 1.29.3`.

The integration lives in `src/directlink/`. RustDesk's connection path has two
small hooks. A `directlink-<peer UUID>` target resolves to the stable loopback
forward allocated by DirectLink, and its login identity is sent as a loopback
address so the existing direct-IP admission path remains in charge. No codec,
capture, transport encryption, or renderer implementation is replaced.

The backend owns one worker thread and one Tokio runtime. The Windows runner stops the worker before DLL teardown. Unix uses an exit hook. Shutdown sends a
private exit message, waits for that worker, and lets DirectLink reap the
Sidecar it started. The profile lock prevents a second embedded owner from
sharing the same network profile.

The controlled listener is a loopback-only TCP listener paired with a UDP port
reservation. The service is disabled in the DirectLink ACL until the listener is
ready. Revocation closes admission, writes and reads back the ACL, then releases the sockets. Enabling requires an available port and the legacy wildcard direct-server switch to be off. A conflict leaves the user’s settings intact and reports an error.

Windows packages stage the M0 Zero-TUN EasyTier pair and verify both executable
digests before installation. The PE import audit remains a release check, so the
bundle does not require Packet.dll, wpcap.dll, or Npcap.

## Evidence

The isolated Linux two-instance test runs in a fresh user, mount, PID, and
network namespace. It completed the following sequence with RustDesk's native
`Client::start` and login challenge.

1. Pairing and authenticated peer discovery with TCP and UDP ACL sentinels set
   to `0`.
2. Enabling the controlled service, answering the native password challenge, receiving authenticated PeerInfo and a nonempty encoded Xvfb desktop frame.
3. Revoking exposure and rejecting a new connection.
4. Releasing the forward to the internal `127.0.0.1:0` anchor, reacquiring the
   same stable port, and receiving a second challenge.
5. Killing only the test instance's Sidecar PID, observing supervisor recovery,
   and completing another challenge.
6. Leaving the profile and exiting both instances with no profile control or
   Sidecar files left behind.

The test is `scripts/backend_e2e.py`. Its fixture only uses loopback, temporary
profiles, private credentials, and PID handles created by the fixture.

## Known limits

The additional unfiltered upstream workspace run stopped in `hbb_common`. The
NAT64 test expected the external DNS lookup to fail. The WebSocket test expected
a loopback URI with port 21118 and received 21117. Both assertions originate in
the pinned submodule. Formatting the entire upstream workspace also reports
pre-existing formatting differences and an unavailable generated Sciter module.
