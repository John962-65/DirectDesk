# EasyTier 2.6.4

The Windows x64 archive contains the two unmodified EXEs verified in DirectDesk run 48109353352. Both ordinary and delay imports are audited. Their individual SHA-256 digests also live in DirectLink core-v0.2.0. The package and the runtime verify these digests.

EasyTier is distributed under LGPL-3.0. The corresponding source is EasyTier commit `8428a89d2dabc94c97d370ec607c6ca142473626` plus the DirectDesk patch and reproducible build instructions in this repository. The upstream binary archives for Linux arm64 and macOS are verified before extraction. [Upstream source](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626) · [Source patch](../../patches/easytier-2.6.4-zero-npcap.patch) · [Build instructions and audit](../../docs/ADR-002-rustdesk-integration-and-zero-npcap.md)

## Linux x64 UDP egress and relay recovery

The two files in `linux-x64-udp.zip` use the [Linux UDP patch](../../patches/easytier-2.6.4-linux-udp.patch) on the upstream revision above. On relay-enabled UDP links, active payloads start a bounded probe window with overlapping requests spaced 110 ms apart and individual deadlines adjusted to RTT and jitter. Replies retire in request order. Three consecutive missed probes permit an encrypted two-hop route through a connected, configured seed adjacent to the destination. Two successive replies restore direct delivery. The ordinary heartbeat also schedules a 400 ms recheck when traffic stalls. Each probe retains the two-second deadline and the connection still requires five missed probes without inbound traffic to expire. The send path checks for a live connection while the disconnected peer record awaits cleanup. P2P-only traffic retains its original direct-only policy.

The pinned build used Ubuntu 22.04, Rust 1.100.1, GCC 11.4, Clang 14 headers and protoc 3.12.4. Run these commands from the DirectDesk checkout with the toolchain, libclang, protobuf compiler and OpenSSL development files installed. Supply the absolute path of the build directory as `build_prefix` to remap local source paths. For a nonstandard Clang installation, set `BINDGEN_EXTRA_CLANG_ARGS` to `-isystem <clang-resource-directory>/include`.

```sh
build_prefix="$PWD"
git clone https://github.com/EasyTier/EasyTier.git build/easytier-linux
cd build/easytier-linux
git checkout --detach 8428a89d2dabc94c97d370ec607c6ca142473626
git apply ../../patches/easytier-2.6.4-linux-udp.patch
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_STRIP=symbols
export RUSTFLAGS="-C link-arg=-Wl,--as-needed --remap-path-prefix=$build_prefix=/build"
export CFLAGS="-ffile-prefix-map=$build_prefix=/build"
export CXXFLAGS="$CFLAGS"
cargo +1.100.1 build --locked --release -p easytier --no-default-features --features smoltcp,socks5,kcp,quic,websocket,aes-gcm --bin easytier-core --bin easytier-cli
sha256sum target/release/easytier-core target/release/easytier-cli
```

The archive has two members at its root, `easytier-core` and `easytier-cli`. To distribute a modified build, replace the archive and update the three Linux x64 digests in `pins.json`. Verify extraction with `python3 scripts/stage_sidecar.py build/linux-pair` from the DirectDesk root. The desktop and headless Linux packages both include the pair. Campus endpoint exchange is part of the DirectDesk desktop service.
