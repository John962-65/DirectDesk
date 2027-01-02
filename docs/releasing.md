# Building and verifying a DirectDesk release

The checked-in gitlinks, patch files, Cargo lockfile, EasyTier digests and workflow tool versions are the inputs. A recursive HTTPS checkout of the public repositories needs standard GitHub Actions checkout permissions and no additional PAT.

```sh
git clone --recurse-submodules https://github.com/John962-65/DirectDesk.git
cd DirectDesk
git checkout <release-tag-or-commit>
git submodule update --init --recursive
python3 scripts/prepare_backend.py
```

The Rust desktop starts in `crates/directdesk`. Preparation materializes the pinned RustDesk, DirectLink, hardware codec and WebRTC trees under `build/`. The `native` feature shares the Rust session engine with the mobile bindings. Video frames go directly to a latest-frame slot and the desktop links the engine as an rlib.

Use Rust 1.89.0, the checked-in Cargo.lock, and the system dependencies and vcpkg checkout from the desktop job in `.github/workflows/ci.yml`. X11 also needs `libxkbcommon-x11-0` at runtime for winit keyboard handling. A desktop build needs Cargo, a native C/C++ toolchain, the system libraries and Python 3.10+. The packaging script stages `build/native` only after verifying the pinned Sidecars. Set `DIRECTDESK_RELEASE_TAG` for a tagged distribution. For repeat builds, set `CARGO_TARGET_DIR` to a local cache outside the checkout. Keep generated worktrees separate when building mobile and desktop concurrently.

## Hardware video and tunnel checks

Use the full vcpkg history at the CI revision. RustDesk pins historical NVIDIA and AMD headers in its manifest. Install dependencies from the prepared tree, for example on Linux x64 with VA-API and DRM development packages available.

```sh
"$VCPKG_ROOT/vcpkg" install --x-manifest-root="$PWD/build/rustdesk" --x-install-root="$VCPKG_ROOT/installed" --triplet x64-linux --host-triplet x64-linux
python3 scripts/build_backend.py
python3 scripts/build_backend.py --print-features
```

Set both triplets to the same native target, including `x64-windows-static` on Windows. The manifest builds FFmpeg as a host dependency. Linux x64 builds check the FFmpeg archive for H.264 and HEVC support via NVENC, NVDEC, AMF and VA-API before compiling the desktop. If VA-API is missing, check that pkg-config can find `libva` and `libva-drm` inside the vcpkg build environment and rebuild FFmpeg.

The desktop builds enable `native,hwcodec` on all platforms. Native desktops upload NV12 planes to OpenGL where supported and fall back to RGBA. Linux Intel iHD can use an aligned NV12 surface and VA-API VideoProc readback. Linux NVDEC can reuse a page-locked NV12 buffer of up to 16 MiB per decoder. Both optimizations fall back to standard FFmpeg transfers on unsupported layouts or allocation failure. Both peers negotiate the codec. On Linux the backend CI test runs TCP and UDP sessions without GPU devices. Run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --udp --nvidia` on a supported NVIDIA workstation to additionally require an H.264 or H.265 desktop frame. For a rendered session run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --nvidia`. It checks the UDP P2P route on both sides of login, two different desktop frames and the negotiated codec in the quality monitor. These checks use a fresh local network namespace and Xvfb. Public NAT traversal has its own two-runner workflow.

### Interactive video checks on Linux

Use a release bundle and its matching test executable. The following checks open separate Xvfb desktops, negotiate H.264 through the isolated ID and NAT fixtures, select each picture preset in the real menu, and verify the frame target on the sender.

```sh
python3 scripts/desktop_e2e.py "$binary" build/native --id-mode ice-nat-quality --relay-delay-ms 50 --video 3840x2160 --video-rtt-ms 40 --vaapi
python3 scripts/desktop_e2e.py "$binary" build/native --id-mode ice-nat-quality --relay-delay-ms 50 --video 1920x1080 --video-rtt-ms 9 --video-fps 120
```

The first command uses the VA-API render node. The second uses NVIDIA. Compare builds at the same resolution and simulated round trip. Frame targets are 60 (default), 90 or 120. The sender reports capture, conversion and encoding time in microseconds. The viewer reports queue, decode and wait for paint in milliseconds. Count each decoded frame and each submitted frame separately. The physical panel can refresh more slowly. For each of hover, click and drag, the script measures 30 events after warm-up. The visible sample includes input delivery, a patch drawn in response on the receiver and the changed pixel in the viewer. Both endpoints share the test machine's resources.

By default the viewer fits the source into an 1100 × 800 window. Add `--video-fullscreen` to either command for a second measurement at native resolution. After the windowed picture preset checks, the script enters fullscreen with F11, verifies the viewer dimensions and hidden toolbar, samples a moving scanline for eight seconds, then measures input-to-visible latency and returns to the original direct session. The `FULLSCREEN` counts are observed changes per second. Xvfb uses software OpenGL for the viewer even with hardware video codecs. Reading pixels can stall drawing or miss updates. Measure physical refresh separately on a real panel.

Use `--video-seconds 45` to collect 45 samples per preset, up to 20 seconds of fullscreen updates and ten clicks after two seconds of idle time. The relay traffic check continues every six samples. Add `--gpu-viewer --video-fullscreen` for an isolated NVIDIA viewer with Sway, Xwayland, XRandR and a headless render node at `/dev/dri/renderD128`. The check requires the NVDEC to OpenGL path on every preset.

On native desktop OpenGL with an NVIDIA driver, CUDA maps the two video textures for a device-side copy. When registration fails, the viewer can stage packed NV12 in one reusable pixel unpack buffer up to 12.66 MiB per active renderer. Check playback after switching between 1080p, 4K and a rotated display. A failed mapping retries the current frame with direct plane uploads. Intel, software OpenGL and OpenGL ES use direct plane uploads. The Xvfb checks exercise the software path. For NVIDIA performance measurements, verify the viewer's OpenGL renderer as well as the video codec.

On NVIDIA Linux X11 hosts, the H.264 and HEVC encoders can pin the two completed X11 slots and upload the changed rectangle into a writable CUDA surface. The first upload, a replaced surface and an invalid rectangle all require a full frame. On the same host, run `cargo test --locked --release -p scrap --features hwcodec --lib -- --ignored nvenc_recovery_frame_decodes_without_history` in `build/rustdesk`. The test drops earlier packets, decodes each requested IDR with a fresh decoder, and checks the updated pixels and static background.

From the repository root, run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --id-mode ice-nat-recovery --relay-delay-ms 50 --nvidia` to check that the same NVENC instance supplies independent frames on both failover and direct preview. Recording and encoders without forced IDR support retain the restart path.

The fullscreen check leaves a live video tab in the background and closes the application with Alt+F4. The viewer must exit successfully within eight seconds and release its standby connection. Use the following variant to exercise the private UDP path with NVDEC. It checks the same exit while a decoder is active and waits for both EasyTier processes by their own PID handles. The regular device-card check covers leaving and rejoining a network.

```sh
python3 scripts/desktop_e2e.py "$binary" build/native --video 3840x2160
```

The direct UDP loss-repair checks run under `cargo test --locked --release -p directdesk`. The sender keeps up to 2,048 packets for up to 240 ms of retry eligibility, about 2.34 MiB of packet data at the maximum payload. A test simulates 1,191-byte packets every 80 μs on a 120 ms path and checks a lost packet across the sequence wrap. The receiver retains matching group masks to suppress late duplicates. The shared repair budget is one fifth of original bytes.

Run the fast packaging checks with `python3 scripts/test_build_helpers.py`. The staging step keeps its download outside the bundle, verifies both members before replacing the pair, and checks existing digests before reusing a cached pair.

Use `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --id-mode native` to exercise an unpaired guest. The isolated directory answers the UDP mapping probe and offers a relay first. It releases the signed direct address 120 ms after the relay request. The test requires a password login, a rendered frame, a live TCP connection to the direct listener and a closed relay. The native preference window starts when a verified relay is ready. It is capped at 400 ms or the configured relay delay, whichever is shorter. The `guest` and `forced` cases cover relay fallback and policy enforcement. The `approval` case opens the receiving connection manager, checks that no video arrives before local consent, and verifies video, mouse input and receiver-side disconnection.

Use `--id-mode ice` for a password-authenticated guest who first receives video over a relay. The test requires a transition to WebRTC, an idle TCP standby, a fresh frame and pointer input in the original tab. The receiver holds the candidate video until the client has verified its first relayed frame. Add `--relay-delay-ms 1000` to introduce one second of delay in each direction on the isolated TCP relay. This requires iproute2 and kernel netem support. The test checks the queue's packet counter before measuring the transition. Repeat with `--id-mode ice-blocked` to verify relay retention and automatic recovery after UDP returns. Use `--id-mode ice-forced` to test the forced relay policy.

Use `--id-mode ice-nat --relay-delay-ms 400` for a full ID desktop across two port-restricted NATs with an 800 ms simulated relay RTT. This fixture gives the signed directory and relay a TCP-only link. The controller uses its default gateway. The host opts in to uplink binding, with a simulated TUN taking ordinary UDP. Repeat with `--id-mode ice-nat-tun` to give both machines the simulated TUN and enable uplink binding on both. The test keeps the first desktop on the relay until both STUN mappings have been reported and the peer packets have failed. It then permits peer traffic, checks the same tab for fresh video and pointer input, and verifies that incoming UDP counters at both routers advance while the standby carries only control messages. The switch timer starts when the routers allow peer packets. With delay enabled, the fixture also measures four alternating mouse moves on each path. It changes the remote background only after the target cursor moves, then samples the local window until the new color appears. The totals include X11 automation and software rendering on a 640 × 480 virtual display. Omit the delay option to run the connectivity checks without netem.

Run `--id-mode ice-nat-alt --relay-delay-ms 50` to keep a 350 ms host path available while a faster 30 ms IPv4 route opens across both NATs. The monitor must report the slow trial and its measured RTT on the relayed desktop. The next ICE attempt uses only mapped IPv4 sockets, with the same local uplink policy. The test checks standby byte counts, both gateway counters, fresh frames and mouse input in the original window. A failed mapping attempt restores the full candidate set. ICE retries also respect the responder's five-second offer interval.

The 50 ms ICE check pacing follows RFC 8445 section 14.2 and the dual-stack test exercises the address-family interleaving described in RFC 8421. Port-block sampling and measured-RTT nomination are DirectDesk policies.

The Linux ID quality test uses python3-pyzbar to decode the displayed phone configuration. It checks the exact field set and confirms the code disappears when hidden or after leaving the page. The simultaneous TCP modes measure recovery with new pixels from an animation marked only after the direct path is cut.

Run each of the following ID modes with `--relay-delay-ms 50`. The test holds back the candidate preview until the first relayed frame is visible, then checks standby byte counts, two fresh video colors, mouse input and UDP counters on the expected interfaces.

* `ice-nat-stride` gives the two routers opposite sequential port allocations. Three STUN destinations answer initial probes out of order. Both ends need a prediction from ordered samples on one socket to reach each other. `ice-nat-wide` uses steps of +30 and −20. `ice-nat-shift` offsets the next allocation by one port. `ice-nat-skip` consumes one extra allocation.
* `ice-nat-alias` and `ice-nat-host-alias` allow traffic only after the corresponding local socket sends a STUN indication. They use deterministic translations to exercise both directions of the reciprocal exchange, then require just one remaining alias. The host variant also reduces the fixture's descriptor limit to 256. The `ice-nat-two` case suppresses the third STUN response on the stable side and exercises the two-socket fallback. The `ice-nat-two-only` case configures exactly two STUN destinations on the viewer. The `ice-nat-egress` case protects the alternate binding when the second destination only answers a retry. In `ice-nat-egress-missing`, a third configured STUN address also stays silent.
* `ice-nat-early-cut` silently drops the relay in both directions as soon as the viewer displays the direct indicator. Keyboard input, mouse movement and video updates must continue on the original session.
* `ice-nat-loss` drops one in nineteen large UDP datagrams on the video path. `ice-nat-burst` drops two consecutive large datagrams in each group of 31. Require both selective retransmission and parity recovery counters, fresh pixels, keyboard editing and mouse input on direct UDP.
* `ice-nat-clock` requires `libfaketime` on Linux x64. For a nonstandard installation, set `DIRECTDESK_LAB_FAKETIME` to the absolute path of `libfaketimeMT.so.1` for thread-safe clock changes. Only the isolated receiver process tree sees the clock changes. Play a moving desktop while stepping wall time backward by 407, 498 and 808 ms, then advance it repeatedly past the ICE idle timeout and restore it. Verify the applied offsets against monotonic elapsed time, fresh pixels, mouse input, the direct badge and the same 256-byte standby traffic limit as ordinary playback.
* `ice-nat-recovery` checks controller-only, receiver-only and bidirectional UDP outages, then interrupts continuous motion without user input. Start the timer before inserting the first drop rule. Record both the first changed pixels in the session window (two points on a scanline) and the subsequent full screenshot check. Both require the new marker. On keyboard trials, change the background only after the receiver sees the replayed Tab. On the motion trial, use a marker first painted after the cut. Verify subsequent pointer input and the return to direct in the same window. For the 500 ms target use a warm standby with 50 ms delay each way and report every result, including slow samples.
* A new host advertises early input delivery with a backward-compatible standby probe. A new viewer can include up to 4096 bytes from the start of its unacknowledged queue with its return receipt. The host stops direct reads and acknowledges only events already delivered or queued. A simultaneous return, a full input queue or an older peer uses the normal replay for the remaining events. Test with `cargo test --release --lib --features native directlink::route::handoff::` from the prepared desktop source tree.
* `ice-nat-quality` adds 135 ms to each direct uplink. A short delay spike must leave the path direct. Three consecutive faster relay round trips must switch the session. Removing the delay must allow direct recovery.
* `ice-nat-no-backup` closes the fixture's relay TCP sockets after the switch. Keyboard and pointer input must still reach the receiver over WebRTC.
* `ice-nat-sync` requires the first UDP datagrams in both directions to reach a private WAN bridge within the same 8 ms timeout. The bridge counts successful pairs. A missed pair stays blocked for the trial.
* `ice-nat-dual` keeps a 350 ms IPv6 route open while IPv4 STUN replies arrive late. The first trial must choose the 30 ms IPv4 mappings.
* `ice-nat-v6` reverses the preference with a 16 ms IPv6 path and slow IPv4.
* `ice-nat-v6-backup` adds eight IPv6 privacy addresses on an unreachable preferred prefix. Public IPv4 is blocked. Verify two-way data via the surviving IPv6 prefix.
* `ice-nat-pool` makes both gateways translate STUN irregularly. Each gateway permits only the ninth reciprocal trial socket. Verify each endpoint releases every unused trial socket.
* `ice-nat-tcp` randomizes UDP on both gateways and allows simultaneous TCP open. `ice-nat-tcp-only` drops all forwarded UDP, including STUN, with gateway sharing enabled. Both tests check bidirectional TCP traffic, zero direct UDP traffic, video, input and restoration of the same standby desktop after a silent TCP outage.
* `ice-nat-tcp-off` disables TCP punching on one endpoint and requires zero peer TCP attempts at both gateways during the first trial.
* `ice-nat-pmp-lease` requires an explicit PCP version rejection. The companion `ice-nat-denied` case rejects PCP, then injects a stale version error and requires zero fallback requests. The local NAT-PMP gateway drops the first mapping request, sends an unrelated internal port, grants a 30-second lease, renews it and verifies deletion.
* `ice-nat-multi` gives each end 32 additional container addresses. IPv4 peer traffic is blocked. The first trial must carry video and input over IPv6 within the normal candidate limit.
* `ice-nat-blocks` gives each router a different port-preserving range and an unreachable first STUN URL on the controller. The only usable server drops a packet and sends invalid responses before the valid mapping.
* `ice-nat-backup` lets the first STUN server respond until the only usable source block. A second responder must map the same bound socket to complete the trial.
* `ice-nat-split` rewrites only the STUN flow. Each peer must offer its already bound UDP base port for the mutually port-preserving route. Exercise this case with both desktops updated.
* `ice-nat-egress` gives each side a different translated UDP port block. The client's first STUN server always responds with an unusable allocation. Its second STUN server shares a mapping with the peer only in a low source block. It drops the first binding and answers retries 90 ms later than the first server.
* `ice-nat-carrier` adds a second public address to the controller gateway. The two fastest STUN servers see the same unusable exit. Only the third observes the peer-facing exit, and only one local source block gives a matching translated port.
* `ice-nat-cgnat` adds a home NAT with a separate shared-address subnet on each side of the multi-egress fixture. Both access links add delay and jitter. New frames and input must cross all four routers.
* `ice-nat-random` randomizes the port on each of the four routers. STUN and peer-facing allocations are disjoint at each carrier. Verify continued relay input and no automatic lease.
* `ice-nat-lease` and `ice-nat-host-lease` assign disjoint random external ports to the STUN and peer destinations on both gateways. Only the controller or only the receiver opts into a temporary ID mapping. The receiver-only run also adds 32 virtual IPv4 addresses on each side to check that the gateway-facing socket is advertised. Both runs check bidirectional gateway counters, new frames, mouse input and verified teardown of the UDP rule.
* `ice-nat-hotspot` adds a separate handset NAT and a variable-delay cellular link behind the client gateway. Both ends block public STUN. Only the receiving desktop can request an IGD lease.
* `ice-nat-pcp` presents a private WAN with a PCP proxy. It drops the first MAP request. Verify the same socket, nonce and payload on retry, the short lease renewal and deletion. `ice-nat-stale` only returns a mismatched nonce and must keep the session on relay.
* `ice-nat-lease-off` and `ice-nat-occupied` use the same destination-dependent gateways. The relay must carry input after the first trial, with no mapping changes under the default setting or when every candidate port belongs to another application.
* `ice-nat-revoke` toggles the actual desktop mapping checkbox before login and again during the connected session. `ice-nat-owner` substitutes a different mapping owner before disconnect. `ice-nat-unreachable` issues a lease but blocks peer traffic. These cases require prompt removal on opt-out or trial failure and preservation of other owners' entries.
* `ice-nat-cold` blocks every initial mapping. Only the second configured STUN service can answer on the sole port-preserving block.
* `ice-nat-dtls` allows IPv6 checks but drops the handshake. The authenticated desktop must move to IPv4 without a second login.
* `ice-nat-dtls4` filters IPv4 handshake traffic and blocks public IPv4 hairpinning. The desktop must work over IPv6.
* `ice-nat-uplink` blocks STUN at the host. The host opts into a read-only gateway lookup and the guest retains default routing.
* `ice-nat-pmp` blocks STUN at both ends. Only NAT-PMP external address queries work on the two port-preserving routers.
* `ice-nat-uplink-off` keeps the default uplink option off. Peer traffic remains possible but the desktop must stay on the relay until STUN returns.
* `ice-nat-campus` disables public hairpinning and rewrites the outer ports. Two mock gateways allow read-only WAN queries. Only traffic between their private uplinks can deliver the guest desktop.
* `ice-nat-campus-local` blocks STUN on both routers. Only previously signaled gateway-facing host ports can complete the trial.
* `ice-nat-campus-off` disables campus trials on the controller. The relay must stay in use until the public path becomes available.

The separate backend `--nat` fixture checks bidirectional guest data behind two port-restricted NATs while a simulated TUN captures unbound UDP. It drops the first STUN request, sends stale, wrong-type and wrong-source replies, and exercises both complete descriptions and a trial where only late mappings are exchanged.

Run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --outage` to measure visible recovery. The isolated three-node fixture keeps a connected TCP relay with 25 ms per hop and 35 ms one-way UDP. After login it blackholes the UDP path, changes the receiver desktop and requires fresh pixels in the same window within two seconds. It exercises pointer input over the standby route and then restores UDP. Only fixture Sidecars have automatic peer discovery suppressed.

For ID session upgrades, run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --id-mode late`. Repeat with `--service` to test the two-owner case, or `--nvidia` for hardware video. The signed fixture first opens a password-authenticated relay desktop. An isolated UDP path becomes available later. The test requires the original relay to close, new video to render, remote pointer movement to reach the receiver, and repeated ID and card selection to reuse one tab and forward. The printed handoff duration starts when the UDP path is observable on the host.

Three more ID modes test recovery. `slow` adds 60 ms each way, `congested` delays only after the small echo probes, and `interrupted` holds the candidate preview until timeout and then disables incoming control during the retry. Each must preserve the original relay until a healthy authorized path succeeds. For a live trial the median of three RTTs must stay within 20 ms or 25% of the median of the three most recent relay heartbeat samples, whichever margin is larger, capped at 300 ms. With no positive heartbeat sample the initial limit is 75 ms. The frame acknowledgement budget is 750 ms plus twice the measured trial RTT. Capture time is excluded. Ordinary failed trials back off for 2, 5, 10, 20, 40 and then 60 seconds. After a return to standby, the first new direct trial waits 2 seconds. Repeated outages double that wait up to 32 seconds. A minute of stable direct connectivity resets the delay.

Run `python3 scripts/lan_screen_e2e.py <release-bundle>` on Linux for two independent GUI logins, local consent, mouse crossing, drag interruption, DHCP renumbering, login restart, a minimized GTK edge drop, local file approval and refusal, pointer movement during a 24 Mbit/s copy, partial transfer cleanup, transfer SHA-256 comparison and credential revocation. The fixture requires Bubblewrap, private network namespaces, Xvfb, AT-SPI, xdotool, xprop, openbox, iproute2 and an unlocked test keyring created inside each sandbox. The two computers share only a virtual Ethernet segment.

For an isolated route change test, run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --routes --one-way-ms 35 --relay-hop-ms 25`. The three peers share a private network namespace. Each direct UDP datagram incurs the specified delay. A relay round trip crosses four delayed TCP legs. Both peers first enforce the community P2P-only policy. They then enable the same-network relay, authenticate one RustDesk session, and attach a delayed direct path. A unique echoed message drains old video before each keyframe request. The updated Linux x64 pair must decode a fresh 800×600 frame within two seconds after either a 2.5-second UDP outage or a permanent cut. The test checks both original connection IDs after the transient outage and the stable forwarded port after failover. A warm, reachable relay is required for this test.

Use `--adaptive` for an animated desktop on a real UDP tunnel. A temporary RTT increase from 20 to 410 ms exercises the encoder's bitrate and FPS controls. The test checks that they recover after the delay is removed and decodes another frame in the same session. Use `--wake` for the local and delegated Wake-on-LAN tests. They use a disposable veth pair, inspect the full Magic Packet, and check the cooldown, revocation and absence of desktop permissions. Hardware power-on requires a target with working standby power and firmware support.

Run the desktop checks from the repository root with the same `VCPKG_ROOT` and target directory as the build.

```sh
cd build/rustdesk
cargo test --locked --release -p directdesk
cargo clippy --locked --release --no-deps -p directdesk --all-targets -- -D warnings
cargo test --locked --release -p rustdesk --lib --features native,hwcodec -- native:: directlink:: client::video_pipeline:: server::video_qos::
```

Run desktop Cargo commands inside `build/rustdesk` so the engine's `.cargo/config.toml` selects the static MSVC runtime and macOS login-window section. Return to the repository root for the Python commands. The Linux UI tests use an isolated D-Bus session with AccessKit and AT-SPI, Xvfb, software OpenGL and a separate receiver display. Use `build/native` as the release bundle and `build/native/sidecar` as the sidecar directory. The CI workflow obtains the matching `librustdesk` test executable from Cargo's JSON output. Run `python3 scripts/lan_screen_e2e.py build/native` to exercise two isolated LAN logins, authorization, drag-and-drop, transfer interruption, login reconnection and revocation.

For GPU measurements run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --video 3840x2160`. Repeat at `2560x1440` and `1920x1080`. The fixture uses an isolated Xvfb screen with moving color bands, NVENC, an authenticated EasyTier UDP session, CUDA decoding and RGB conversion. Nine seconds of warm-up precede 20 one-second samples. Each BENCH line records actual codec selection, median and 95th-percentile capture, conversion and encoding durations, 95th-percentile decode and frame intervals in microseconds, throughput and per-second counts. `--min-fps N` checks every measured second. An actual display or game needs a separate presentation and input-latency measurement. Set `DIRECTDESK_BENCH_AVC=1` to request AVC.

Use `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --video 3840x2160` and repeat with `2560x1440` and `1920x1080` for a complete Linux window. The WINDOW line reports 20 one-second samples after nine seconds of warm-up. The quality monitor measures decoded frames. A scanline across the scaled 1100×780 client window counts visible updates and can miss changes between polls or outside the sampled row. Both desktop endpoints run on the same workstation in an isolated Xvfb session. Test physical display refresh and input latency separately.

For automatic UDP traversal run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --nat`. Add `--nvidia` to require H.264 or H.265. Linux needs bubblewrap, iproute2, nftables and user namespaces. The fixture builds two independent port-restricted NAT gateways, two STUN listeners and a separate signaling-only EasyTier seed inside a private network with no uplink. It redirects the STUN list to those listeners and routes unbound IPv4 UDP to a dummy interface in each test namespace. The Linux x64 patch binds STUN and hole-punch sockets to the live default uplink when device binding is enabled. A blocked path must stay pending. Once the gateways allow outbound peer traffic, both nodes must discover their UDP path automatically. The test then stops the seed, checks the same authenticated desktop stream across EasyTier's five-second connection re-selection interval and requests another frame. Timings start at the firewall change and end when both nodes report the selected path.

## Linux from the integrated release bundle

Ubuntu 22.04 x64 needs `dpkg-deb`, `mksquashfs`, `tar`, `curl` and Python 3.10+. The script downloads the pinned Type 2 runtime and verifies its digest. With the Rust bundle in `build/native` built by `scripts/build_backend.py`, run:

```sh
export CARGO_TARGET_DIR="$PWD/build/headless-target"
cargo build --manifest-path upstream/directlink/Cargo.toml --locked --release -p directlinkd
python3 scripts/package_linux.py v0.1.0-rc.1 --daemon "$CARGO_TARGET_DIR/release/directlinkd"
python3 scripts/release_files.py summarize v0.1.0-rc.1 --linux-only
(cd build/dist && sha256sum --strict -c SHA256SUMS.txt)
```

The packager extracts the DEB, uses the AppImage's own runtime to extract its SquashFS, and unpacks the headless archive. It verifies both executables against the Linux pins and compares each packaged license to its source. The systemd files are checked without installing a host service. Use an empty output directory for each version. The Linux-only manifest covers the local artifacts. The release manifest additionally requires the two Windows and two macOS files.

## Android ARM64 preview on a Linux x64 builder

Run `python3 scripts/prepare_backend.py --mobile` in the mobile checkout, then generate the FRB bindings with the `mobile-bridge` job in `.github/workflows/ci.yml`. The job is available through the manual `mobile_bridge` input. Set `ANDROID_HOME`, `ANDROID_NDK_HOME`, `JAVA_HOME` and `VCPKG_ROOT` for this builder. Use JDK 17, Gradle 8.11.1, Android platform 36, Build Tools 36.0.0 and NDK 28.2.13676358. Put Gradle, Flutter 3.24.5, Rust 1.89.0 and the Android platform tools on PATH.

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --locked --version 3.1.2
bash build/rustdesk/flutter/build_android_deps.sh arm64-v8a
(cd build/rustdesk/flutter && flutter pub get --enforce-lockfile)
python3 scripts/package_android.py v0.1.0-alpha.9 --build 9 --test-signing --output build/android-preview
```

The test signing flag requires a prerelease revision. For distribution, supply the local signing configuration in the generated Android project's `key.properties` and omit the flag. The packager verifies the APK signature, application ID, version, SDK, release mode, every ARM64 ELF header, and all license and notice bytes. Use a separate output directory from the desktop release manifest.

For the UI check, install python3-qrcode and the API 34 Google APIs x86_64 emulator image with ARM64 translation and allow the test account to open KVM. The Linux desktop test prerequisites also apply. The command creates an isolated network and PID namespace, a new AVD and a private ADB server. It installs the APK, checks that an empty ID is rejected, imports a signed test directory through the gallery, checks both cancellation and confirmation, completes a password login, receives two distinct screen colors and checks taps on the receiver. The emulator uses its own temporary profile and exits after the test.

```sh
python3 scripts/android_e2e.py <librustdesk-test-binary> <sidecar-dir> <arm64-apk>
python3 scripts/android_e2e.py <librustdesk-test-binary> <sidecar-dir> <arm64-apk> --tablet
```

## Desktop test packages

Start the full matrix with a version string to generate installers and the matching checksums for a test branch. The package version is independent of Git tags. Use the `installers-*` and `test-checksums` artifacts from one successful run. The synthetic `test-only-guest-msi` artifact is for the clean Windows installer test.

```sh
gh workflow run ci.yml --ref refactor/rust-native -f release_tag=v0.1.0-rc.14
# Once the run completes, set RUN_ID to its numeric ID.
gh run download "$RUN_ID" --pattern 'installers-*' --dir desktop-test
gh run download "$RUN_ID" --name test-checksums --dir desktop-test
```

From the downloaded directories, collect the seven deployment files, the license ZIP and `SHA256SUMS.txt` in one directory. Run `sha256sum --strict --check SHA256SUMS.txt` there before installing.

### Windows-only test build

For a branch build, choose a package version that sorts after the installed MSI. The command below builds the installers as an Actions artifact. Replace the example ref and version with the intended test inputs. Check the run commit before copying the files to another computer.

```sh
gh workflow run ci.yml --ref test/id-p2p-rc3 -f windows_only=true -f release_tag=v0.1.0-rc.3
gh run download <run-id> -n installers-x64-windows-static -D windows-test
(cd windows-test && sha256sum -c SHA256SUMS.txt)
```

The default manual CI matrix still tests all desktop architectures. Tag publication runs through `release.yml`.

## Candidate and tag

1. Confirm `main` is clean, both repositories are accessible with public read access, and the intended commit passed the full-history Gitleaks scan. Verify that the gitlink dereferences to `be56eb8113f421365843c9314fe7324ab55dc128`.
2. For a build-only rehearsal run `gh workflow run release.yml --ref main -f version=v0.1.0-rc.1`. It uploads the verified `release-assets` workflow artifact. Manual dispatch creates neither a tag nor a Release.
3. To publish the tested commit, run the commands below, substituting the full commit ID. GitHub marks `-alpha`, `-beta` and `-rc` releases as pre-releases. Windows encodes the channel and sequence in the third numeric MSI version field for upgrades from alpha through final. The asset filename retains the distribution version.
4. Open **Actions → DirectDesk release** for the tag. Confirm that the Linux job verified the three archives, the Windows job extracted the offline EXE, verified its MSI and audited both PE tables, and macOS mounted and verified both DMGs. The publish job re-downloads all assets from a draft and checks their bytes before making the release visible.

```sh
git fetch origin main --tags
git tag -a v0.1.0-rc.1 <tested-commit> -m "DirectDesk v0.1.0-rc.1"
git push origin refs/tags/v0.1.0-rc.1
```

The release has seven binary packages, a license ZIP and `SHA256SUMS.txt`. From an empty directory run `gh release download v0.1.0-rc.1 -R John962-65/DirectDesk` followed by `sha256sum --strict -c SHA256SUMS.txt`. The Windows package is unsigned. The macOS bundle uses an ad-hoc signature. Native installation, platform permissions and real cross-machine sessions are the RC acceptance tests.

## Optional guest ID deployment

Run an independent RustDesk OSS directory and relay with one signing key. Set both services to require the server key (the literal option `-k _`). For an ID port of 22116, allow TCP 22115–22117 and UDP 22116. Use a working directory private to the services. Keep the private signing key there.

Prepare an external JSON file with exactly two string fields. Set `server` to the directory DNS name or IPv4 address including the port and `key` to the Base64 public key from `id_ed25519.pub`. Anyone with the installer can read both fields. Keep deployment files outside the public source and CI artifacts.

* On Linux, install the file at `/etc/directdesk/id.json` with root ownership. Make the directory and file readable but writable only by root. Restart DirectDesk when idle.
* On Linux, install `msitools` and `python3-olefile`. Run `python3 scripts/configure_id_msi.py original.msi /path/to/id.json guest.msi` on the unsigned Windows installer. The optional `relay` field takes up to six comma-separated endpoints. The tool removes duplicates, escapes IPv6 brackets and checks the 1024-byte limit on the registry value. It assigns fresh package and product codes, preserves the upgrade code, verifies the embedded cabinet and checks the physical primary-key order of the MSI Registry table. Windows Installer can reject out-of-order keys with error 2211 during FileCost. Hash the resulting MSI and distribute that file to guests. The original EXE contains the generic MSI.
* A manually configured ID server, relay, API or key takes precedence as a set. With the deployment active, DirectDesk uses the next port for the relay, isolates saved peer settings by server key, and suppresses cached public account credentials. The host still requires normal approval or a password. Removing the managed configuration restores the previous directory on restart.

Packaging CI creates two guest MSIs on Linux with reserved `.invalid` hostnames. A clean Windows runner checks administrative extraction, a fresh install, an in-place upgrade, repair and uninstall. The short-lived `test-only-guest-msi` artifact is for this check only.

Managed desktop connections enable UDP punching and WebRTC by default. A direct attempt gets a one-second head start before a relay can race a slow TCP punch. A failed relay leaves the original direct attempt running. The OSS directory does not exchange encrypted ICE offers. When a session starts on the relay, DirectDesk negotiates a direct upgrade over the authenticated desktop channel after login. Explicit transport preferences and the relay delay in local settings take precedence.

To check a guest build, use two clean profiles with the same directory. Enter only the host ID, verify the native approval or password prompt, and check fresh video and pointer input after login. Repeat with peer UDP blocked to verify the relay path. A successful ID lookup alone says nothing about the eventual media path.
