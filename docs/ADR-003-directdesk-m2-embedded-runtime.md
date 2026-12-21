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
ready. Revocation closes admission, writes and reads back the ACL, then releases the sockets. Both sockets must be available before the ACL can open.

DirectDesk reserves TCP and UDP 21128 on loopback. Before starting the Sidecar,
the desktop owner migrates the RustDesk service entry from the shared core's
21118 default under the profile lock. The controller also uses this entry for
its forwarding destination, so both endpoints need the upgrade. Stable local
ports stay keyed by device and service. A failed connection ends at the
configured port, keeping standalone RustDesk outside the retry path.

Desktop builds skip the native wildcard Direct IP listener and RustDesk LAN
broadcasts, including when a legacy option is present. Authenticated discovery
uses DirectLink's UDP 41109. Standalone RustDesk can bind its own TCP 21118
and UDP 21119 before or after DirectDesk starts.

Linux uses `org.directdesk.directdesk` for the GTK application ID and the
session bus interface that handles tray activation and links. Each desktop
application can receive its own requests regardless of startup order.

Windows packages stage the M0 Zero-TUN EasyTier pair and verify both executable
digests before installation. The PE import audit remains a release check, so the
bundle does not require Packet.dll, wpcap.dll, or Npcap.

## Flutter and build entry points

Run `git submodule update --init --recursive` and `python3 scripts/prepare_backend.py` to create the build tree. The native matrix generates the FRB bindings in that tree, then runs `python scripts/build_backend.py` with the pinned vcpkg libraries. M0 can still build the clean submodule independently.

Flutter calls `DirectLinkBackend` in `flutter/lib/directlink/backend.dart`. Its request and event methods use the generated native bridge. Device arguments use the persistent UUID. The returned snapshot includes session phase and controlled state. The `acceleration` operation returns the current settings, signaling mode, seed addresses, transport and live measurement status. Modify the returned options and pass the complete object to `setAcceleration`. The diagnostics export consumes the last successful report and accepts a new JSON or Markdown path. `leaveNetwork` completes credential deletion before the next join.

## Evidence

The isolated Linux two-instance test runs in a fresh user, mount, PID, and
network namespace. It completed the following sequence with RustDesk's native
`Client::start` and login challenge.

1. Pairing and authenticated peer discovery with TCP and UDP ACL sentinels set
   to `0`.
2. Enabling the controlled service, answering the native password challenge, receiving authenticated PeerInfo and a nonempty encoded Xvfb desktop frame.
3. Refusing to expose a port already occupied on UDP, revoking admission while an existing TCP stream stays open, and forcibly disconnecting that stream on request.
4. Releasing the forward to the internal `127.0.0.1:0` anchor, reacquiring the
   same stable port, and receiving a second challenge.
5. Killing only the test instance's Sidecar PID, observing supervisor recovery,
   and completing another challenge.
6. Leaving the profile and exiting both instances with no profile control or
   Sidecar files left behind.

The test is `scripts/backend_e2e.py`. The default fixture uses loopback,
temporary profiles, private credentials, and PID handles created by the fixture.
The additional `--nat` test creates two isolated routed networks and verifies
automatic UDP traversal through a pair of port-restricted NAT gateways.

## Known limits

The unmodified upstream tests need controlled DNS responses for NAT64, a
non-loopback interface for WebRTC, and an unprivileged identity for Unix IPC.
A local rerun supplied these in a private network namespace with synthetic
addresses and a fresh profile per test binary. All 141 `hbb_common` tests and
all 269 regular Flutter-enabled `librustdesk` tests passed. The separate
two-instance fixture exercised the one ignored integration entry point.

The Windows and macOS jobs build the native application and exercise the
embedded backend tests. The encoded video frame test uses two Linux processes
and an Xvfb display. The Windows and macOS capture and consent paths still
need an interactive session on those platforms.

## M4 service profiles and desktop authorization

The installed RustDesk service owns the DirectLink runtime and Sidecar. The
interactive window attaches through RustDesk's protected local IPC. Closing
the window releases its attachment. The native display process can accept
desktop streams while the window is closed. The machine profile is bound to
the local account that creates or joins its network, using the Unix peer UID
or the Windows pipe client's token SID. Leaving that network releases the
binding after profile cleanup. To move a network from an M3 user profile,
obtain its pairing code before installation and join it from the service GUI.
The service receives its own device identity.

Native RustDesk confirmation or password verification is the default. For
passwordless desktop sessions, enable local control and device trust on the
host, then enroll each peer by checking its public key on that device. The
peer signs a challenge bound to both devices and the native session's
ephemeral keys. The host makes a single-use grant valid for up to 30 seconds.
Disabling trust or revoking a peer invalidates pending grants. Force disconnect
also closes current tunnel sessions. OS login and native two-factor checks
continue to apply.

Interface, default-route and wake notifications refresh discovery and proxy
exclusions. A campus probe failure leaves healthy sessions running. After 12
seconds of consecutive local RPC failures, the supervisor replaces its own
Sidecar and reapplies the stored ACL and internal forwarding anchor.

The Linux regression test is `scripts/service_e2e.py <test-binary> <sidecar-dir> --accounts`.
It uses a private PID and network namespace, a simulated seat, two ordinary
local account identities, Xvfb and a mock Mihomo controller. The test checks
an established stream after GUI exit, denied cross-account operations,
native desktop frames under both authentication modes, and short and
sustained RPC outages. Interactive login screens, Windows UAC, macOS capture
permissions and physical suspend require native hardware acceptance.
