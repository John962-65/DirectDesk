# Security and vulnerability reporting

## Access and credentials

The Remote control page starts ID requests through the configured RustDesk ID service. A reachable ID permits a login request. The host controls access through native approval and password settings. The one-time password is masked by default. Revealing it lasts up to 15 seconds. A recent device name is a display hint. Its ID determines the requested destination. The private incoming-control switch only governs DirectLink access. Disabling it still permits native ID requests under the host’s native policy.

When the native UDP and TCP desktop attempts race without WebRTC, a ready encrypted relay can yield to a direct path for up to 400 ms. Both handshakes must establish encryption and verify the same ID signing key. A directory entry alone cannot displace the relay. This choice happens before the login prompt. All native approval and password requirements still apply.

For automatic desktop login, a secure host with private control enabled may include a fresh salted digest of its private device UUID in the encrypted challenge. A controller requires the verified ID signing key, a unique online LAN or P2P match and a second signed RustDesk handshake over the loopback forward. It checks the encrypted response against the same live device before switching. Display names play no part in authentication. The match is scoped to this login. It creates no permanent ID mapping or trust entry.

Until the switch succeeds, the original ID stream stays available. Private setup has a three-second budget. A mismatch, a timeout, an older peer or a forced relay leaves authentication on the original stream. Only a verified private session can request a Mode B grant for that ID. An explicit approval request or a session carrying server control restrictions stays on its original path. To use only the private network, start from a device card. The community P2P-only policy applies to the overlay. Native ID connections have separate relay settings.

Live path upgrades require an authorized, encrypted ID desktop and a verified host signing key. Both endpoints must support the protocol. A user-forced relay or a restricted session keeps its original transport. A private trial must match the host's fresh private device hint and pass incoming-control checks before preview and commit.

An unpaired guest can try direct WebRTC after the first frame when both endpoints allow it. The encrypted desktop carries the offer, answer and DTLS fingerprints. ICE reveals candidate network addresses to the authenticated peer and uses STUN for public mappings. An explicit application proxy, WebSocket transport or disabled WebRTC suppresses guest trials. The host rate-limits offers and creates a separate ICE agent per trial. Both endpoints require a direct candidate pair. The new stream must prove the original host ID and signing key and match the desktop nonce.

For either path, an expiring single-use ticket binds the trial to its session and path type. The original authenticated session must claim the ticket before any preview. A fresh keyframe receipt on the candidate path and a matching commit on the original stream authorize the switch. Existing login permissions carry over. Private-network membership and trusted-device grants require separate enrollment.

With incremental signaling, each trial has a random identifier and accepts at most 24 candidate messages of up to 1 KiB each. DirectDesk filters address families, UDP transport, component and candidate type before adding a candidate. The original authenticated, encrypted session carries all trial messages. Retransmissions use the original socket, check the STUN server address and transaction ID, and require a Binding Success response. A pending trial can allocate up to four additional IPv4 STUN sockets in two batches. Selection or closure stops outstanding direct STUN attempts. Older clients use a bounded SDP exchange.

Failed trials release the candidate and keep the relay. A committed switch closes the original relay. A later loss of guest WebRTC connectivity can require reconnection. Private recovery depends on the overlay policy and route convergence. A self-hosted overlay may use its own relay. LAN-only and community P2P-only modes require a working direct path.

When proxy coordination is enabled, the local user agent can add public addresses for the locally configured ID service, relay and default STUN servers to Mihomo's TUN exclusions. Entries affect system routing to these addresses. Guest-provided ICE candidates never supply exclusion rules. On Linux a profile with both proxy coordination and device binding enabled can bind the trial's IPv4 STUN sockets to the selected uplink.

Windows and Linux users can also allow the ID trial to use a local gateway without pairing. This separate local option defaults to off. It may bypass a system TUN and reveal the uplink address to the selected STUN servers and the authenticated remote desktop peer. It applies to the trial's IPv4 STUN sockets and direct data on those sockets. The peer cannot select a network adapter or change routing policy. Windows keeps system routing when multiple eligible gateways are present.

Each private desktop socket holds an independent lease on the stable loopback port. In service mode the protected IPC connection owns that lease. Cancelling login, closing the last session or exiting the controller releases its claim. The daemon reclaims unused forwards during its health check. The background tunnel and other active clients keep their own leases.

DirectDesk's private-network path starts with TCP and UDP exposure disabled. The controlled-desktop switch binds the RustDesk direct-IP listener to loopback and adds its internal port to the overlay whitelist. Revoking exposure denies new connections. Use **force disconnect** to tear down existing tunnel sessions. Other RustDesk access methods have their own access settings.

- **Mode A (default)** uses native local approval or a RustDesk password. Sharing a network invite grants network membership. The controlled device still applies its service ACL and session authentication.
- **Mode B (opt-in)** requires the controlled user to enable trusted-device access and pin each allowed device's identity. The network metadata channel authenticates its messages with HMAC and fresh challenges. The host verifies the pinned Ed25519 proof and binds a single-use grant to the specific device, challenge and encrypted desktop channel for at most 30 seconds. Revoking the device or disabling Mode B makes subsequent connections fall back to Mode A. Use force disconnect for an active session.
- Treat a pairing URI, a saved invite and an exported relay configuration as credentials. Keep them in owner-only storage. Privately verify the device fingerprint before approving a pin. The 60-second QR timer hides the image. A copied invite can still be used after the timer expires. If the network secret is disclosed, provision a fresh network and re-pair devices.
- Network secrets use Windows Credential Manager, macOS Keychain or Linux Secret Service. Headless Linux falls back to a separate owner-only `0600` credential file in a private directory. EasyTier reads a restricted per-instance configuration via `-c`. This file contains the material needed to start the Sidecar. Normal shutdown removes it. A crash can leave it behind until the next startup.
- The OS-authenticated service IPC checks the claiming account. Closing the GUI leaves a service-owned tunnel online. Administrator/root privileges, local access to the service account and access to EasyTier's own loopback RPC are part of the host trust boundary. Protect access to shared hosts accordingly.
- Pairing data copied on Windows is marked for clipboard-history exclusion. On macOS it is marked concealed/transient. DirectDesk clears its current copy after approximately 30 seconds if unchanged. Other clipboard applications may already have read it.

## Wake authorization

A local wake request broadcasts a standard 102-byte Wake-on-LAN packet to UDP port 9 on active, directly connected private IPv4 networks with broadcast support and a prefix length of 16 through 30. DirectDesk excludes its overlay. The MAC address is visible to other hosts on these LANs. A Magic Packet carries no secret and provides no proof that a machine powered on.

A remote helper requires a separately enrolled private-network device UUID and Ed25519 public key. The helper stores a fixed unicast MAC for each requester in its protected policy. The authenticated metadata exchange binds a fresh challenge to the requester, helper and wake operation. A caller cannot choose a destination, MAC or payload. A helper rate-limits authorized sends to one per ten seconds. Revoke the wake grant on the helper to stop future requests. Removing the last wake grant closes the metadata listener when trusted access is also disabled. Incoming desktop access, trusted login and wake grants have separate controls.

## Android preview

The ARM64 preview uses its own application ID and the native ID server's verification and login flow. Use pre-release test signatures only for isolated evaluations. A distribution build requires a private release keystore. Keep signing keys and local signing properties outside version control. Verify the APK digest and signer before installing an update.

## Campus acceleration

Campus UPnP is opt-in. Each desktop asks a local IGD for a 180-second lease for the two encrypted EasyTier listeners on a single external port in 41112–41127. DirectDesk checks both protocols for conflicts, verifies each response and renews after 65 seconds. It verifies ownership again before deletion. An abrupt shutdown relies on the router expiring the lease. Only use this option on networks where you can authorize port mappings.

Peers exchange their mapped addresses and ports via the authenticated overlay metadata service. The private or shared address range must match on both ends unless a matching direct CIDR was explicitly configured. Network members can see these addresses. Remote desktop access still requires the service ACL and Mode A or B. Turning off UPnP releases the application's mappings. Linux x64 users who want system policy routing for UDP probes can turn off outbound device binding.

## Distribution and reporting

Download binaries from this repository's Releases and verify their digest against the same release manifest. Source for the application and its bundled components is identified in the notices. Windows installers and macOS DMGs are currently distributed without publisher signing or notarization. [Releases](https://github.com/John962-65/DirectDesk/releases) · [Notices](THIRD_PARTY_NOTICES.md)

Use **Security → Report a vulnerability** when available. If private reporting is unavailable, open an issue titled **Private security contact requested** with a way to reach you and wait for a private channel before sharing details. Include the affected tag, OS, impact and redacted reproduction steps in the private report. Keep pairing URIs, unredacted logs, raw controller responses, addresses, and credentials out of public issues. [Security tab](https://github.com/John962-65/DirectDesk/security) · [Contact request](https://github.com/John962-65/DirectDesk/issues/new)

如发现安全问题，请优先私下报告。若 Security 页面没有私密报告入口，可开仅请求私下联系的 Issue。拿到私密渠道后再提供版本、系统、影响与脱敏复现步骤。请勿公开配对码、原始日志或网络配置。
