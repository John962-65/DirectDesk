# Security and vulnerability reporting

## Access and credentials

DirectDesk's private-network path starts with TCP and UDP exposure disabled. The controlled-desktop switch binds the RustDesk direct-IP listener to loopback and adds its internal port to the overlay whitelist. Revoking exposure denies new connections. Use **force disconnect** to tear down existing tunnel sessions. Other RustDesk access methods have their own access settings.

- **Mode A (default)** uses native local approval or a RustDesk password. Sharing a network invite grants network membership. The controlled device still applies its service ACL and session authentication.
- **Mode B (opt-in)** requires the controlled user to enable trusted-device access and pin each allowed device's identity. The network metadata channel authenticates its messages with HMAC and fresh challenges. The host verifies the pinned Ed25519 proof and binds a single-use grant to the specific device, challenge and encrypted desktop channel for at most 30 seconds. Revoking the device or disabling Mode B makes subsequent connections fall back to Mode A. Use force disconnect for an active session.
- Treat a pairing URI, a saved invite and an exported relay configuration as credentials. Keep them in owner-only storage. Privately verify the device fingerprint before approving a pin. The 60-second QR timer hides the image. A copied invite can still be used after the timer expires. If the network secret is disclosed, provision a fresh network and re-pair devices.
- Network secrets use Windows Credential Manager, macOS Keychain or Linux Secret Service. Headless Linux falls back to a separate owner-only `0600` credential file in a private directory. EasyTier reads a restricted per-instance configuration via `-c`. This file contains the material needed to start the Sidecar. Normal shutdown removes it. A crash can leave it behind until the next startup.
- The OS-authenticated service IPC checks the claiming account. Closing the GUI leaves a service-owned tunnel online. Administrator/root privileges, local access to the service account and access to EasyTier's own loopback RPC are part of the host trust boundary. Protect access to shared hosts accordingly.
- Pairing data copied on Windows is marked for clipboard-history exclusion. On macOS it is marked concealed/transient. DirectDesk clears its current copy after approximately 30 seconds if unchanged. Other clipboard applications may already have read it.

## Distribution and reporting

Download binaries from this repository's Releases and verify their digest against the same release manifest. Source for the application and its bundled components is identified in the notices. Windows installers and macOS DMGs are currently distributed without publisher signing or notarization. [Releases](https://github.com/John962-65/DirectDesk/releases) · [Notices](THIRD_PARTY_NOTICES.md)

Use **Security → Report a vulnerability** when available. If private reporting is unavailable, open an issue titled **Private security contact requested** with a way to reach you and wait for a private channel before sharing details. Include the affected tag, OS, impact and redacted reproduction steps in the private report. Keep pairing URIs, unredacted logs, raw controller responses, addresses, and credentials out of public issues. [Security tab](https://github.com/John962-65/DirectDesk/security) · [Contact request](https://github.com/John962-65/DirectDesk/issues/new)

如发现安全问题，请优先私下报告。若 Security 页面没有私密报告入口，可开仅请求私下联系的 Issue。拿到私密渠道后再提供版本、系统、影响与脱敏复现步骤。请勿公开配对码、原始日志或网络配置。
