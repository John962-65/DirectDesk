# DirectDesk third-party notices

DirectDesk is an independently packaged remote desktop application. Its integration code and the combined RustDesk application are distributed under GNU AGPL version 3. The release commit, submodule gitlinks, Cargo lockfile, Flutter lockfile and platform build recipes identify the code that produced each release. The application sidebar links to its source revision. [DirectDesk source and tags](https://github.com/John962-65/DirectDesk/tags) · [AGPL text](LICENSE)

| Component | Corresponding source and modifications | License |
| --- | --- | --- |
| RustDesk 1.5.4 | Commit `244a2dc3e66453747902824b618f5a73dfd17d80`, including hbb_common `4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae`. DirectDesk applies the RustDesk integration patch, [mouse sharing and file transfer hooks](patches/rustdesk-1.5.4-cross-screen.patch), [desktop clipboard and display hooks](patches/rustdesk-1.5.4-workspace.patch), [hbb_common ICE overlay](patches/hbb-common-direct-ice.patch), service identity, Rust modules, and Flutter overlay via `scripts/prepare_backend.py`. | AGPL-3.0. Copyright RustDesk contributors and Purslane Tech Pte. Ltd. [Source](https://github.com/rustdesk/rustdesk/tree/244a2dc3e66453747902824b618f5a73dfd17d80) |
| WebRTC.rs 0.13.0 | RustDesk fork at `49c89bd8d30e6e62e4c1a96cee38fdc11f79ef63`. The [webrtc-util 0.11.0 patch](patches/webrtc-util-udp-device.patch) adds per-trial IPv4 socket binding on Linux and Windows. The [webrtc-ice 0.13.0 patch](patches/webrtc-ice-stun.patch) adds validated STUN retries, staggered local port blocks, paced dual-stack checks measured-RTT nomination and monotonic keepalive and disconnect timers for authenticated ID trials. The [direct repair patch](patches/webrtc-direct-repair.patch) adds bounded loss recovery, adapts retransmission timing and uses a monotonic clock for SCTP round trips and packet lifetimes. | MIT or Apache-2.0. [Source](https://github.com/rustdesk-org/webrtc/tree/49c89bd8d30e6e62e4c1a96cee38fdc11f79ef63) |
| DirectLink core-v0.2.0 | Commit `be56eb8113f421365843c9314fe7324ab55dc128`. The desktop embeds the bridge, core and platform crates plus the `m4`, `routes`, `campus`, `child-wait`, `wake`, `proxy`, `ice`, `owner` and `id-lease` overlays in `patches/directlink-core-v0.2.0-*.patch`. The optional Linux tunnel CLI and installer come directly from the pinned commit. | Apache-2.0. [Source and license](https://github.com/John962-65/DirectLink/tree/be56eb8113f421365843c9314fe7324ab55dc128) |
| EasyTier 2.6.4 | Commit `8428a89d2dabc94c97d370ec607c6ca142473626`. Linux x64 uses the DirectDesk UDP binding and recovery patch. Linux arm64 and macOS use upstream release executables. Windows distributes the pair built with the DirectDesk Zero-Npcap patch described below. They run as separate processes. | LGPL-3.0 with incorporated GPL-3.0 terms. Copyright EasyTier contributors. [Source](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626) · [Release archives](https://github.com/EasyTier/EasyTier/releases/tag/v2.6.4) |
| LAN mouse sharing | [snow 0.10.3](https://crates.io/crates/snow/0.10.3) implements the Noise XX handshake and the encrypted transport for independently paired desktops. | MIT, Copyright (c) 2021 Jake McGinty. |
| Linux pointer sharing | [x11rb 0.13.1](https://crates.io/crates/x11rb/0.13.1) for X11, [ashpd 0.9.3](https://crates.io/crates/ashpd/0.9.3) and [reis 0.4.0](https://crates.io/crates/reis/0.4.0) for Wayland portal and EIS support. Exact archive checksums in Cargo.lock. | x11rb MIT or Apache-2.0. ashpd and reis MIT. |
| desktop_drop 0.4.4 | The [pinned Flutter plugin](https://pub.dev/packages/desktop_drop/versions/0.4.4) is patched in a private build directory for window-specific drops and copy-only transfers. DirectDesk adds a [temporary drop target](src/cross_drop) at the active display edge. | Apache-2.0. [Plugin patch](patches/desktop-drop-0.4.4.patch) |
| eframe, egui and epaint 0.33.3 | The native desktop shell, accessibility and OpenGL presentation use the locked Rust crates. The epaint_default_fonts package supplies Hack, Ubuntu Light and emoji fonts. The CJK fallback is loaded from the operating system. | MIT or Apache-2.0 for code. Font terms are included in [native-ui.txt](packaging/licenses/native-ui.txt). [Source](https://github.com/emilk/egui/tree/0.33.3) |
| fontdb 0.23.0, rfd 0.15.4 and qrcodegen 1.8.0 | Font discovery, native file dialogs and QR encoding. | MIT. [License texts](packaging/licenses/native-ui.txt) |
| Flutter and Dart packages | Android and iOS retain the Flutter UI and generated mobile bindings. | Flutter BSD-3-Clause and individual plugin licenses. [Flutter license](packaging/licenses/Flutter-BSD.txt) |
| libaom, libvpx, libyuv and Opus | Software codecs and image conversion are built with the upstream RustDesk vcpkg overlay and vcpkg commit `9e593bb18ea69cc5095e012465dcd675a822ed0d`. | BSD-family notices are included under `licenses/`. [Build inputs](https://github.com/rustdesk/rustdesk/tree/244a2dc3e66453747902824b618f5a73dfd17d80/res/vcpkg) |
| texture_rgba_renderer 0.0.16 | Commit `42797e0f03141dc2b585f76c64a13974508058b4`. The legacy Flutter desktop reference compiles DirectDesk's pixel-buffer exchange against the plugin's public header. The Flutter widget and method channel use the pinned plugin API. | Apache-2.0. [Upstream plugin](https://github.com/rustdesk-org/flutter_texture_rgba_renderer/tree/42797e0f03141dc2b585f76c64a13974508058b4) · [Linux channel](src/linux_texture.cc) · [Buffer exchange](src/linux_texture.rs) |
| Hardware video codecs | RustDesk hwcodec 0.8.0 at `ec38ebaf2454269d4c5668a57e3813c6e5541be7` uses externals at `8903740a1f47884906a6e347ad3d8d56304d9771` and FFmpeg 7.1.1 with RustDesk's overlay. DirectDesk applies [the video codec patch](patches/hwcodec-0.8.0-low-latency.patch) and copies the Linux [VA-API surface](src/vaapi_desktop.h) and [CUDA download](src/cuda_readback.h) helpers before building the application. Windows enables FFmpeg GPL components. The Linux and macOS builds use the LGPL configuration. | [hwcodec source](https://github.com/rustdesk-org/hwcodec/tree/ec38ebaf2454269d4c5668a57e3813c6e5541be7) · [FFmpeg](https://github.com/FFmpeg/FFmpeg/tree/n7.1.1) · [build flags and patches](https://github.com/rustdesk/rustdesk/tree/244a2dc3e66453747902824b618f5a73dfd17d80/res/vcpkg/ffmpeg). The release includes GPL-2.0 and LGPL-2.1 texts and notices for NVIDIA headers, AMD AMF and Intel Media SDK dispatch. |
| AppImage Type 2 runtime | Linux AppImage prefix from the upstream `20251108` build, commit `dd6cebedcbddde9c82f89b011e8e1d40b6e43868`. The embedded runtime lists its dependencies and their licensing links with `--appimage-help`. | MIT and upstream dependency licenses. [Runtime source and build inputs](https://github.com/AppImage/type2-runtime/tree/dd6cebedcbddde9c82f89b011e8e1d40b6e43868) |
| WiX Toolset 4.0.6 | The Windows EXE contains the WiX Burn engine and standard bootstrapper application. | Microsoft Reciprocal License (MS-RL). [Source and license](https://github.com/wixtoolset/wix/tree/v4.0.6) |

## EasyTier Linux x64 source correspondence

The Linux x64 desktop and service packages include EasyTier 2.6.4 at the commit above with DirectDesk changes to IPv4 UDP egress, active UDP health probes and temporary two-hop failover through a configured same-network relay. The same release includes the patch, binary digest manifest, LGPL and GPL texts. Rebuild the two separate executables from the corresponding source, or replace the pair in the installed sidecar directory. [Source patch](patches/easytier-2.6.4-linux-udp.patch) · [Build recipe](vendor/easytier/README.md)

## EasyTier Windows source correspondence

Check out the EasyTier commit above, apply the patch from the **same DirectDesk tag** and use the locked Windows x64 MSVC build in `.github/workflows/m0-transport.yml`. The patch gates the pnet-based fallback under the `faketcp` feature. The feature list used for the distributed pair is `smoltcp,socks5,kcp,quic,websocket,aes-gcm`. The files installed on Windows are the two audited outputs of build 48109353352. The archive and executable hashes in `vendor/easytier/pins.json` establish the correspondence. Each installer includes that manifest, the patch, and the LGPL and GPL texts. No Npcap files are distributed. [Exact patch](https://github.com/John962-65/DirectDesk/blob/main/patches/easytier-2.6.4-zero-npcap.patch) · [M0 build](https://github.com/John962-65/DirectDesk/actions/runs/48109353352) · [Audit](docs/ADR-002-rustdesk-integration-and-zero-npcap.md)

To build a modified Windows pair for your distribution, use the same build recipe and update your distribution's archive, executable pins and embedded expected hashes in DirectLink to match the new binaries. The full license texts and upstream copyright notices accompany the installers and the release license archive. [DirectDesk release build](https://github.com/John962-65/DirectDesk/blob/main/.github/workflows/release.yml)

## LAN and Wayland pointer support

The MIT terms below cover snow, Copyright (c) 2021 Jake McGinty, ashpd, Copyright (c) 2020 Bilal Elmoussaoui, and reis, by the reis contributors.

~~~text
MIT License

Copyright (c) 2020 Bilal Elmoussaoui

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
~~~

## Windows gamepad client

The Windows controller receiver links [vigem-client 0.1.4](https://crates.io/crates/vigem-client/0.1.4). ViGEmBus is an optional, separately installed driver.

Copyright (c) 2021 Casper <CasualX@users.noreply.github.com>

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
