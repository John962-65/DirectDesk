# Building and verifying a DirectDesk release

The checked-in gitlinks, patch files, Cargo lockfile, EasyTier digests and workflow tool versions are the inputs. A recursive HTTPS checkout of the public repositories needs standard GitHub Actions checkout permissions and no additional PAT.

```sh
git clone --recurse-submodules https://github.com/John962-65/DirectDesk.git
cd DirectDesk
git checkout <release-tag-or-commit>
git submodule update --init --recursive
python3 scripts/prepare_backend.py
```

The integrated sources are in `build/rustdesk` and `build/directlink`. Generate FRB and build the native bundle with the tool versions, dependency setup and commands from `.github/workflows/ci.yml`. Set `DIRECTDESK_RELEASE_TAG` when building a tagged distribution to embed its display version. The Xcode and MSVC jobs run on their native architecture. Ordinary main pushes compile the anonymously cloned public core and run the history scanner. The release workflow reuses the desktop jobs and takes packaging inputs from the same checkout.

## Hardware video and tunnel checks

Use the full vcpkg history at the CI revision. RustDesk pins historical NVIDIA and AMD headers in its manifest. Install dependencies from the prepared tree, for example on Linux x64 with VA-API and DRM development packages available.

```sh
"$VCPKG_ROOT/vcpkg" install --x-manifest-root="$PWD/build/rustdesk" --x-install-root="$VCPKG_ROOT/installed" --triplet x64-linux --host-triplet x64-linux
python3 scripts/build_backend.py
python3 scripts/build_backend.py --print-features
```

Set both triplets to the same native target, including `x64-windows-static` on Windows. The manifest builds FFmpeg as a host dependency. Linux x64 builds check the FFmpeg archive for H.264 and HEVC support via NVENC, NVDEC, AMF and VA-API before compiling the desktop. If VA-API is missing, check that pkg-config can find `libva` and `libva-drm` inside the vcpkg build environment and rebuild FFmpeg.

The desktop builds enable `hwcodec` on all platforms and `vram` on Windows x64. Both peers negotiate the codec. On Linux the backend CI test runs TCP and UDP sessions without GPU devices. Run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --udp --nvidia` on a supported NVIDIA workstation to additionally require an H.264 or H.265 desktop frame. For a rendered session run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --nvidia`. It checks the UDP P2P route on both sides of login, two different desktop frames and the negotiated codec in the quality monitor. These checks use a fresh local network namespace and Xvfb. Public NAT traversal has its own two-runner workflow.

Run the fast packaging checks with `python3 scripts/test_build_helpers.py`. The staging step keeps its download outside the bundle, verifies both members before replacing the pair, and checks existing digests before reusing a cached pair.

Use `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --id-mode native` to exercise an unpaired guest. The isolated directory answers the UDP mapping probe and offers a relay first. It releases the signed direct address 120 ms after the relay request. The test requires a password login, a rendered frame, a live TCP connection to the direct listener and a closed relay. The native preference window starts when a verified relay is ready. It is capped at 400 ms or the configured relay delay, whichever is shorter. The `guest` and `forced` cases cover relay fallback and policy enforcement.

For ID session upgrades, run `python3 scripts/desktop_e2e.py <librustdesk-test-binary> <release-bundle> --id-mode late`. Repeat with `--service` to test the two-owner case, or `--nvidia` for hardware video. The signed fixture first opens a password-authenticated relay desktop. An isolated UDP path becomes available later. The test requires the original relay to close, new video to render, remote pointer movement to reach the receiver, and repeated ID and card selection to reuse one tab and forward. The printed handoff duration starts when the UDP path is observable on the host.

Three more ID modes test recovery. `slow` adds 60 ms each way, `congested` delays only after the small echo probes, and `interrupted` holds the candidate preview until timeout and then disables incoming control during the retry. Each must preserve the original relay until a healthy authorized path succeeds. For a live trial the median of three RTTs must stay within 20 ms or 25% of the median of the three most recent relay heartbeat samples, whichever margin is larger, capped at 300 ms. With no positive heartbeat sample the initial limit is 75 ms. The frame acknowledgement budget is 750 ms plus twice the measured trial RTT. Capture time is excluded. Ordinary failed trials back off for 2, 5, 10, 20, 40 and then 60 seconds.

For an isolated route change test, run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --routes`. Three fixture processes share a loopback-only namespace. The test holds back automatic direct connections so it can check discovery in P2P-only mode, then authorizes a self-hosted relay. It opens one native password-authenticated session, adds a UDP link with 15 ms delay each way, and cuts that link to force relay fallback. At each stage the client requires a fresh RustDesk echo followed by an encoded video frame on the original stream. The test first drops UDP for 2.5 seconds and verifies both original connection IDs after a fresh frame. It then cuts UDP permanently and starts the fallback probe immediately. Recovery uses the native 30-second no-data deadline. The test reports the application round trip, the first fresh frame and the point when both route snapshots have also been confirmed. Public hole punching and interactive display latency require their own measurements.

For automatic UDP traversal run `python3 scripts/backend_e2e.py <librustdesk-test-binary> <sidecar-dir> --nat`. Add `--nvidia` to require H.264 or H.265. Linux needs bubblewrap, iproute2, nftables and user namespaces. The fixture builds two independent port-restricted NAT gateways, two STUN listeners and a separate signaling-only EasyTier seed inside a private network with no uplink. It redirects the STUN list to those listeners and routes unbound IPv4 UDP to a dummy interface in each test namespace. The Linux x64 patch binds STUN and hole-punch sockets to the live default uplink when device binding is enabled. A blocked path must stay pending. Once the gateways allow outbound peer traffic, both nodes must discover their UDP path automatically. The test then stops the seed, checks the same authenticated desktop stream across EasyTier's five-second connection re-selection interval and requests another frame. Timings start at the firewall change and end when both nodes report the selected path.

## Linux from the integrated release bundle

Ubuntu 22.04 x64 needs `dpkg-deb`, `mksquashfs`, `tar`, `curl` and Python 3.10+. The script downloads the pinned Type 2 runtime and verifies its digest. With the Flutter bundle built by `scripts/build_backend.py`, run:

```sh
export CARGO_TARGET_DIR="$PWD/build/headless-target"
cargo build --manifest-path upstream/directlink/Cargo.toml --locked --release -p directlinkd
python3 scripts/package_linux.py v0.1.0-rc.1 --daemon "$CARGO_TARGET_DIR/release/directlinkd"
python3 scripts/release_files.py summarize v0.1.0-rc.1 --linux-only
(cd build/dist && sha256sum --strict -c SHA256SUMS.txt)
```

The packager extracts the DEB, uses the AppImage's own runtime to extract its SquashFS, and unpacks the headless archive. It verifies both executables against the Linux pins and compares each packaged license to its source. The systemd files are checked without installing a host service. Use an empty output directory for each version. The Linux-only manifest covers the local artifacts. The release manifest additionally requires the two Windows and two macOS files.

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
