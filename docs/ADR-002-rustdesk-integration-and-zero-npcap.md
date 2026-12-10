# ADR-002　RustDesk 基线、Windows Zero-TUN 与信令模式

2026-12-09 完成 DirectDesk 路线 1 的三项 M0 可行性验证。传输验证采用独立进程，桌面验证采用锁定的原版 RustDesk。复现入口为本仓库的三个手动 Actions 工作流。

## 固定输入

| 组件 | 版本及 Git 对象 | 固定方式 |
| --- | --- | --- |
| RustDesk | `1.5.4` · `244a2dc3e66453747902824b618f5a73dfd17d80` | `upstream/rustdesk` 是 gitlink，根目录 LICENSE 与上游 LICENCE 相同（AGPL-3.0） |
| RustDesk hbb_common | `4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae` | 上游嵌套 gitlink |
| EasyTier | `v2.6.4` · `8428a89d2dabc94c97d370ec607c6ca142473626` | 按提交检出，加本仓库补丁，以 `--locked` 编译（LGPL-3.0） |
| DirectLink | `v0.1.0` · `ea2fdb3c4ce8d0fe994e6e5bfd29243759c5958a` | 转发锚点、白名单和官方发布物摘要的对照版本 |

GitHub Releases 的 `latest` 和稳定版列表均指向 2026-12-05 发布的 1.5.4。2026-12-08 发布的 1.5.5 带有 `prerelease: true`。初始骨架通过子模块保留完整上游来源，M0 的探针和构建工作流在 DirectDesk 根目录单独维护。[RustDesk 正式版本](https://github.com/rustdesk/rustdesk/releases/tag/1.5.4) · [EasyTier 源版本](https://github.com/EasyTier/EasyTier/tree/8428a89d2dabc94c97d370ec607c6ca142473626)

## M0.1　Windows 静态导入与数据面

**决策。** 固定 Windows x64 MSVC，关闭默认 features，显式启用 `smoltcp,socks5,kcp,quic,websocket,aes-gcm`。客户端使用 `no_tun=true`、`use_smoltcp=true`、`enable_encryption=true` 和 AES-GCM。显式携带 AEAD 避免裁剪加密后端时落入上游 XOR 默认值。保留用户态 port-forward、RPC、ACL 和 UDP 打洞，使用系统 IP Helper 枚举 Windows 网卡。

- Windows 目标的 `cargo tree -i pnet_datalink` 为 `easytier 2.6.4 → pnet 0.35.0 → pnet_datalink 0.35.0`。EasyTier 的 pnet 是常规依赖。pnet_datalink 在 `src/bindings/winpcap.rs` 声明 `#[link(name = "Packet")]`，其 Windows 接口枚举调用 `PacketGetAdapterNames`。[FFI 声明](https://github.com/libpnet/libpnet/blob/97ece70e2f87744f2ab47b4177c3888289f89a8f/pnet_datalink/src/bindings/winpcap.rs#L357) · [枚举调用](https://github.com/libpnet/libpnet/blob/97ece70e2f87744f2ab47b4177c3888289f89a8f/pnet_datalink/src/winpcap.rs#L342)
- 默认 `faketcp` 的二层收发会调用 pnet。即使关闭 fake TCP，`common/network.rs::collect_interfaces_windows` 在 `SystemNetworkInterface::show()` 错误时仍引用 pnet 枚举。补丁按 `faketcp` 编译这个回退分支。裁剪构建的 Windows 系统枚举失败时返回空候选，保留诊断警告。此时已有显式种子仍可尝试，依赖本机接口候选的直连可能受影响。[EasyTier 接口枚举](https://github.com/EasyTier/EasyTier/blob/8428a89d2dabc94c97d370ec607c6ca142473626/easytier/src/common/network.rs#L294)
- `socks5` 同时管辖运行中的端口转发管理器。Linux 负对照省略该 feature 后，控制面接受添加规则，但客户端连接回环用户端口被拒。补回后，保留 `socks5_portal` 未配置，数据面回显通过。锚点遵循 DirectLink `SMOLTCP_ANCHOR`，TCP 两端均为 `127.0.0.1:0`。

| 实验 | 可复核结果 |
| --- | --- |
| 官方 x64 core | SHA-256 `da7eb2d24b5416f3d3407636949e964a0750e3f9dc53a828cb6799a57ead445d`。普通导入有 `packet.dll`，延迟导入无命中，两表均未发现 `wpcap.dll` |
| 相同 features 的 Windows 源码 A/B 对照 | 在同一 runner 使用相同工具链和 Cargo 参数。仅撤回补丁时，core 的普通导入仍有 `packet.dll`，延迟导入无命中，SHA-256 为 `8df5abff739179562eeb9f284f4bb6b5d92751169fe0dd5ffdebaf23be52b7bf`。应用补丁后，core 和 CLI 两张表均零命中。[构建及干净机器复测 48109353352](https://github.com/John962-65/DirectDesk/actions/runs/48109353352) |
| Linux x64 裁剪版 | 真实进程、回环承载、禁用 STUN 和打洞。初始 TCP/UDP `["0"]` 均阻断，显式放行后 TCP 两轮随机载荷回显，每轮删除后 RPC 仅剩锚点。UDP 正对照回显，恢复哨兵后两种协议都拒绝，同一发送端 peer ID 持续有效 |
| Windows x64 裁剪版 | Windows Server 2022 x64 原生 MSVC 构建。另一台全新 runner 通过 Npcap/NPF 与 DLL 检查，core 和 CLI 两张 PE 表零命中，两轮 TCP 回显及 TCP/UDP 正反对照均通过 |

Windows 探针分别读取普通和延迟导入目录，审计 core 与 CLI。验证机独立于构建机，仅接收这两个 EXE，检查 Npcap/NPF 服务、驱动和系统、应用、PATH 中的抓包 DLL 后再运行 TCP/UDP 探针。仅检查文件名、CLI 返回码或连接本地监听都不足以代替对端的随机载荷回显。

## M0.2　公共节点与自营中继

**决策。** 两端均保留 `private_mode=true` 和独立网络身份。2.6.4 的 `PeerManager::add_client_tunnel_with_peer_id_hint` 在出站握手后把异网种子交给 foreign-network client。`private_mode` 的异网准入检查位于 `add_tunnel_as_server`，匹配密钥或受信 credential 的分支有例外。[EasyTier peer_manager.rs](https://github.com/EasyTier/EasyTier/blob/8428a89d2dabc94c97d370ec607c6ca142473626/easytier/src/peers/peer_manager.rs)

| 客户端配置 | 社区公共撮合 | 自营私网且允许业务中继 |
| --- | --- | --- |
| 种子与身份 | 使用运营者明确开放的共享种子。两台客户端共享自己的随机身份 | 客户端和受控中继使用同一网络名、密钥 |
| `private_mode` | 客户端 `true`。远端运营者须允许该异网接入 | 客户端与中继均 `true` |
| `p2p_only` | 客户端 `true`，强制业务流量需要 P2P | 客户端 `false`，允许打洞失败时经授权中继传送 |
| 其余开关 | 加密开启、客户端禁止为其他异网中继、允许 UDP 打洞 | 同样加密。允许同一私网使用自营中继。只有明确运营共享服务时才放开异网准入 |

- 两台独立 GitHub Linux runner 分别生成临时 X25519 密钥，互换一次性公钥并在内存中派生本轮测试身份。每台只配置同一个**外部公共 TCP 种子**，启用 `p2p_only`。双方 STUN 类型均为 PortRestricted（枚举 5）。两种客户端 `private_mode` 值均完成共享节点握手、发现另一台指定节点、建立公网 UDP P2P，并经隧道完成随机 TCP 回显。探针要求对端连接为 UDP、目的为全局可路由地址，且 RPC 的手工直连集合为空。[双机探测 48106920501](https://github.com/John962-65/DirectDesk/actions/runs/48106920501)
- 本地独立进程六组对照：共享种子接受异网出站客户端的两种 `private_mode` 值。自营私有种子接受同身份的两种客户端。异名异密钥连接私有种子时均遭拒。另以三节点、禁用 P2P、仅有中继路由的拓扑做负/正对照，`p2p_only=true` 的载荷未到达服务，`false` 取得回显。
- 公共双机实验使用 SHA-256 固定的上游 Linux x64 发行包。用户态转发、ACL 与 PE 对照使用本次源码构建。ubu-r 到最初选用的示例种子一度能建立 TCP，但 EasyTier 未形成已认证 peer。实际部署应以协议握手和对端回显判断可用性。

## M0.3　RustDesk 构建路径

`git submodule update --init --recursive` 后使用上游 Cargo、Dart lockfile。固定 vcpkg `9e593bb18ea69cc5095e012465dcd675a822ed0d` 和 RustDesk 的 overlay ports。默认以软件编解码的桌面构建验证 Rust FFI、Flutter 和平台链接。硬件编解码、签名、安装、真实桌面互控属于后续验收。

- Ubuntu 22.04 x64 在本机以 Rust 1.75.0 成功执行 `cargo build --locked --bin rustdesk`。上游原生桌面可执行文件为 x86-64 ELF，本次 SHA-256 是 `53bb60bb8ed9b3b4b5c82dc530031205d7048c1d0ea3b62500662edb7e249411`。系统开发包解压到了项目内独立目录，编译通过的产物保存在忽略目录。
- 本机还使用同一 tag 生成的五个 bridge 文件、SHA-256 核对过的 Flutter 3.24.5 Linux SDK（`a7c82f551a9eae018e078f6bb186171e5a77920d35a3d75a61d9a593d0a9e4ae`）和上游下拉菜单 SDK 补丁运行 `python3 scripts/baseline_build.py`。完整 release bundle 内 `rustdesk` 为 52,696 字节，SHA-256 为 `089cd4abf8bbbfaf5ab3bb4dc7b3aee3e98355be1c5179d4689b5fbc18973e6c`。`lib/librustdesk.so` 为 57,235,904 字节，SHA-256 为 `a8974660d37244b212a466e0e4c567c3fb5fb0376c990e76a16b50a58a8a9bc8`。打包后核对全部 Dart 依赖及 git revision 与上游 lockfile 相同。
- CI 按上游配方使用 Flutter 3.22.3、flutter_rust_bridge_codegen 1.80.1 与 cargo-expand 1.0.95 生成桥接代码，桌面 SDK 锁定 Flutter 3.24.5。Windows x64 与 Linux x64 使用 Rust 1.75.0，macOS Intel 使用 1.81.0。分别缓存 Cargo、Flutter SDK/pub 及 vcpkg 编解码库安装目录。三平台以生成的可执行文件和随包 Rust 动态库作为构建断言。
- 桌面工作流上传 `baseline-bridge` 供三个原生作业共用。桌面 bundle 在各自 runner 上校验，Linux 本机副本位于 `upstream/rustdesk/flutter/build/linux/x64/release/bundle/`。Windows 传输可执行文件可从独立工作流的 `zero-tun-x64` 产物下载。

### 本地 Flutter 复现

在 Linux x64 安装上游 README 的桌面开发包，准备 Rust 1.75.0、Flutter 3.24.5、锁定的 vcpkg 与上游 overlay ports。使用原生 runner 已生成的 bridge，或按工作流的 `bridge` job 原样生成。

```bash
gh run download 48116156050 -n baseline-bridge -D upstream/rustdesk
git -C "$FLUTTER_ROOT" apply "$PWD/upstream/rustdesk/.github/patches/flutter_3.24.4_dropdown_menu_enableFilter.diff"
"$VCPKG_ROOT/vcpkg" install --classic --triplet x64-linux \
  --overlay-ports="$PWD/upstream/rustdesk/res/vcpkg" aom opus libvpx libyuv
python3 scripts/baseline_build.py
```

## 复现与变更

```bash
git submodule update --init --recursive
gh workflow run m0-transport.yml
gh workflow run m0-signaling.yml -f public_peer="$M0_PUBLIC_PEER"
gh workflow run m0-baseline.yml
```

`M0_PUBLIC_PEER` 由操作者提供已公开招募客户端的种子 URI。Linux 本地用 `python3 scripts/transport_probe.py "$M0_BIN_DIR"` 和 `python3 scripts/signaling_probe.py controls --bins "$M0_BIN_DIR"` 对实际 core/CLI 执行同一组对照。Windows 在对应锁定源码根目录应用补丁，再构建两个指定二进制。验证工作流使用 Rust 1.95.0、MSVC x64、protoc 31.1，release 构建设置 `CARGO_PROFILE_RELEASE_LTO=false` 和 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`。

```bash
git apply /path/to/DirectDesk/patches/easytier-2.6.4-zero-npcap.patch
cargo build --release --locked -p easytier --no-default-features \
  --features smoltcp,socks5,kcp,quic,websocket,aes-gcm --bin easytier-core --bin easytier-cli
```

| 路径 | 内容 |
| --- | --- |
| `.gitmodules`、`upstream/rustdesk`、`LICENSE`、`.gitignore` | AGPL-3.0 独立仓库与上游稳定提交 |
| `patches/easytier-2.6.4-zero-npcap.patch` | Windows pnet 枚举回退的条件编译 |
| `scripts/spike_node.py`、`scripts/transport_probe.py`、`scripts/pe_imports.py`、`scripts/clean_windows.ps1` | 隔离实例、回显和哨兵拒绝、PE 导入及干净 Windows 环境检查 |
| `scripts/signaling_probe.py`、`scripts/baseline_build.py` | 公共与私有信令对照、上游 Flutter 桌面构建 |
| `.github/workflows/m0-{transport,signaling,baseline}.yml` | 三个独立、手动运行的验证入口 |
| `docs/directdesk_route1_plan.md`、本 ADR | 用户原始任务书、决策与复现实验 |

## 验收记录

桌面矩阵采用 DirectDesk 提交 `80ac5438d0016898c1cdd56d5ec65d12040d1f50`。桥接代码生成、Windows、Linux、macOS 四个作业均以 `success` 结束。[完整三端矩阵 48116156050](https://github.com/John962-65/DirectDesk/actions/runs/48116156050)

| 验证 | 证据 |
| --- | --- |
| Windows 首次完整通过 | [运行 48106391266](https://github.com/John962-65/DirectDesk/actions/runs/48106391266)。下载后分别复核 GitHub artifact ZIP SHA-256 `84111c20bb78c1bf7a812f3f598148f726f72588c911f8e45ede1c5bee2d117e`、core `da531a7fa729fe807fa155bca86f2d25a2473e1373ca4bdff585e8dc9030ba20`、CLI `c190ac8ede1d15630049b4e5a73737c164f90d4d1b084988c445b545f8836427`。两个 EXE 的普通及延迟导入均无 Packet/wpcap |
| Windows 源码 A/B 复测 | 产物名 `zero-tun-x64`，GitHub ZIP SHA-256 为 `276e6f6a93c597d44db47d492fc553821d7cf4225e9449c2c61121b8a48887ab`。下载后在 ubu-r 独立复核两张 PE 表及两个 EXE 的摘要。补丁版 core 为 `56e3f5137011d0947c4ec6ecbe76663d5e2e652e00b3485d85987fcde2cf6f70`，CLI 为 `9a6a665623c2d6265db73a3784e15c048c0f0afa1982681c2c07a7e22cc8ab2a`。[构建](https://github.com/John962-65/DirectDesk/actions/runs/48109353352/job/147629810798) · [干净 Windows 复测](https://github.com/John962-65/DirectDesk/actions/runs/48109353352/job/147654163647) |
| 公共信令 | [运行 48106920501](https://github.com/John962-65/DirectDesk/actions/runs/48106920501)，两个原生节点在两种 private_mode 下的握手、对端路由、公网 UDP 打洞与回显全部通过 |
| Linux 本机与 CI | 上文记录了本机 ELF 与 Flutter bundle 的 SHA-256。Ubuntu 22.04 原生 runner 冷构建与命中编解码缓存后的再次构建均成功。后一次输出的 `rustdesk` 为 52,696 字节，`librustdesk.so` 为 51,055,040 字节。[冷构建](https://github.com/John962-65/DirectDesk/actions/runs/48105256169/job/147620895239) · [缓存构建](https://github.com/John962-65/DirectDesk/actions/runs/48116156050/job/147656233534) |
| Windows 桌面 CI | 首轮 Flutter 已产出 EXE，组包时缺少虚拟显示 DLL。显式构建锁定源码的 `dylib_virtual_display` 工作区成员后，输出目录中 `rustdesk.exe` 为 416,256 字节，`librustdesk.dll` 为 36,960,768 字节，`dylib_virtual_display.dll` 为 309,760 字节。原生作业通过。[Windows 组包检查](https://github.com/John962-65/DirectDesk/actions/runs/48116156050/job/147656233738) |
| macOS 桌面 CI | 两次 Intel 原生构建均生成 `RustDesk.app`，复制原生 `service` 并检查主程序和嵌入 dylib。本轮主程序为 135,040 字节，`liblibrustdesk.dylib` 为 35,782,576 字节。[首次构建](https://github.com/John962-65/DirectDesk/actions/runs/48105256169/job/147620895292) · [同一矩阵复测](https://github.com/John962-65/DirectDesk/actions/runs/48116156050/job/147656233518) |

## 遗留风险

- Windows 免 Npcap 实测覆盖 Server 2022 x64。Windows 11 终端及系统 IP Helper 枚举异常时的多网卡发现仍需真机覆盖。
- 公共节点的运营策略与在线状态会变化。本次两端均为 PortRestricted NAT。对称 NAT、受限 UDP 等拓扑仍可能无法建立 P2P，社区撮合模式此时会拒绝中继业务数据。
- 桌面基线覆盖 x64 软件编解码的 release 构建。Apple Silicon、硬件编解码、安装签名及真实桌面互控留待后续里程碑验收。
