# DirectDesk（路线 1）一体化远程桌面重构计划书（Codex 执行规范版）

> **项目名称（已定案）**：整合桌面端仓库 **`DirectDesk`**（AGPL-3.0） + 独立网络核心库仓库 **`DirectLink`**（Apache-2.0）
> **目标形态**：**单安装包、单窗口、零多软件拼装**的跨平台开源远程桌面软件（基于 **RustDesk 源码二次开发** + **深度复用现有 `DirectLink` Rust 核心库**）
> **目标平台**：**Windows / macOS / Linux 三端双向互控**（含无人值守后台服务模式）
> **开源协议**：整合仓库 `DirectDesk` 采用 **AGPL-3.0**（与 RustDesk 上游一致）；网络核心库 `DirectLink` 保持 **Apache-2.0**；EasyTier 遵守 **LGPL-3.0** 声明

---

## 1. 重构目标与核心体验指标

相比上一代「DirectLink 隧道伴侣 + 外部安装 RustDesk + 单独装 Npcap」的组合形态，路线 1 要一次性解决用户侧的 **4 个核心门槛**：

1. **单安装包零外部驱动**：用户只需下载安装 **1 个软件**，不再单独安装 RustDesk，Windows 端通过 M0 裁剪构建彻底消除单独安装 **Npcap（`Packet.dll`）** 的硬性前置（若 M0 证实上游存在硬依赖则给出明确替代方案）。
2. **单窗口满血远程桌面**：完整继承 RustDesk 的硬件编解码（NVENC / AMF / QuickSync / VideoToolbox / VAAPI）、音频、文件传输、剪贴板、Windows UAC/锁屏服务、macOS 权限与 Linux Wayland/X11 支持，在**同一个主窗口内**点击设备直接进入远程桌面。
3. **零端口记忆、零手动开 Direct IP、免重复输密码**：
   * 被控端由内置核心自动在 `127.0.0.1:<内部端口>` 开启直连监听并联动 EasyTier TCP/UDP 白名单（关闭时恢复 `["0"]` 默认零暴露），彻底消灭手动到 RustDesk 设置里开「直接 IP 访问」；
   * 主控端为每个「目标设备 + 服务」分配**稳定可复用的本地回环端口**，并支持「同网信任设备免重复输密码」与「访客密码/弹窗确认」双认证模式。
4. **保留全部已验证的网络护城河并支持免自建中继**：
   * 完整继承 `DirectLink v0.1.0` 已在真机验证通过的五大能力：**Zero-TUN 零虚拟网卡冲突 + P0 转发锚点**、**Clash Verge / Mihomo TUN 共存守护（含 Windows 服务模式 `verge-mihomo-*` 管道多凭据去重）**、**CGNAT PBA 4 区块（含 Block 0）穿透调优**、**LAN（±180s 容差）与校内加速**、**四层网络一键体检与 100% 脱敏导出（含 Win11 无定位 Wi-Fi 频段/RSSI 回退）**；
   * 中继策略同时支持：**同局域网零服务器直连**、**可选公共/社区打洞信令节点（端到端加密，仅撮合 P2P）**、**自建私有中继（沿用 `deploy/relay`）**。

---

## 2. 总体架构：“薄胶水、厚核心”（Thin Glue, Fat Core）

**核心工程原则**：不要把网络逻辑散落写进 RustDesk 庞大的业务代码里，避免后续合并 RustDesk 上游版本时灾难性冲突。

```mermaid
flowchart LR
    subgraph App["DirectDesk 单一客户端 (Win / macOS / Linux, AGPL-3.0)"]
        UI["RustDesk Flutter UI + DirectLink 面板"]
        Bridge["librustdesk 胶水层 (src/directlink/)"]
        RD["RustDesk 原生远控内核 (编解码/采集/输入/音频/文件/UAC)"]
        Core["directlink-bridge + directlink-core + directlink-platform (复用现有 Rust 库)"]
        Net["裁剪版 EasyTier 2.6.4 (Zero-TUN, 无 Packet.dll)"]

        UI <--> Bridge
        UI <--> RD
        Bridge <--> Core
        Bridge <--> RD
        Core <--> Net
        RD -. "内部 127.0.0.1 稳定端口 / 流" .-> Net
    end

    subgraph Signaling["打洞撮合 / 兜底中继 (三选一)"]
        LAN["同局域网 UDP 41109 (免服务器)"]
        Pub["可选公共打洞信令节点 (端到端加密)"]
        Self["自建私有中继 (deploy/relay)"]
    end

    Net <== "首选 UDP P2P 直连 (约 7-15 ms)" ==> Peer["对端 DirectDesk"]
    Net -. "开场信令 / 弱网兜底" .-> Signaling
```

### 2.1 双仓协同边界

| 仓库 | 职责 | 协议 | CI 速度 |
| :--- | :--- | :--- | :--- |
| **仓库 1：`DirectLink`（现有仓库演进）** | 维护纯 Rust 网络与平台核心：`directlink-core`、`directlink-platform`、新增嵌入式门面 `directlink-bridge`、`directlinkd`（Linux 无头端）、`deploy/relay` | Apache-2.0 | 快（2~5 分钟） |
| **仓库 2：`DirectDesk`（Fork 自锁定版本 RustDesk）** | 仅包含 RustDesk 上游代码 + 极薄的 `src/directlink/` 桥接层 + `flutter/lib/directlink/` UI 页面 + 单安装包打包与三端 CI | AGPL-3.0 | 重（依赖缓存后 15~30 分钟） |

---

## 3. 关键技术设计要点

### 3.1 消灭 Windows Npcap（`Packet.dll`）依赖
已实测官方预编译 `easytier-core.exe`（v2.6.4）的 PE 导入表仅引用了 `Packet.dll`（未静态引用 `wpcap.dll` / `wintun.dll`）。M0 阶段必须定位并消除 `Packet.dll` 导入：
1. 在 EasyTier `v2.6.4` 源码中用 `cargo tree` 定位引入 `Packet.dll` 的具体 crate / feature（通常来自 Windows 链路层抓包、ARP 探测或 TUN/子网代理的可选依赖）；
2. 验证以 **Zero-TUN 最小特性集**（仅保留 P2P、STUN、KCP/QUIC 代理、smoltcp、ACL 白名单、port-forward、RPC）从源码编译 Windows `easytier-core.exe`（或直接库级集成）；
3. 用 PE 导入检查工具确认产物对 `Packet.dll` / `wpcap.dll` 为 **0 引用**，并在**未安装 Npcap 的干净 Windows CI runner** 上跑通完整的 Zero-TUN + P0 归零重连 + ACL 拦截测试；
4. 若 EasyTier 2.6.4 在 Windows 上因源码硬编码无法仅靠 feature 去除，则记录最小补丁或替代传输方案于 `docs/ADR-002-windows-zero-npcap.md`，评审后再进 M1。

### 3.2 `directlink-bridge` 嵌入式接口与 `v0.1.1` 核心补强
在接入 RustDesk 前，先在现有 `DirectLink` 仓库新增 `crates/directlink-bridge` 并补齐 `v0.1.0` 真机验收发现的 3 项关键体验能力：
1. **稳定本地端口分配器（Deterministic Forward Pool）**：
   * 为 `(peer_id, service)` 按哈希映射到固定高位回环端口段（如 `42000–48999`），持久化在配置中，冲突时顺序探测并记录；
   * 确保同一台设备多次重连复用同一 `127.0.0.1:<port>`，RustDesk 的画质偏好、历史卡片和 SSH `known_hosts` 不再频繁失效；
   * 保留已验证的 **P0 `127.0.0.1:0` 占位锚点规则**，保证 EasyTier 转发池永不归零。
2. **退出与切换网络（`leave_network`）**：
   * 原子停止 Sidecar、释放转发、撤销暴露、清理对应系统 Keyring 凭据与本地 profile，让 UI 支持随时切换/重新配对网络。
3. **统一嵌入式运行时门面（`DirectLinkRuntime`）**：
   * 线程安全、支持事件回调（节点上下线、延迟变化、代理协同状态变更），供 RustDesk 的 `librustdesk` 与 `flutter_rust_bridge` 直接调用。
   * 可选按设备保存 SSH 用户名（支持同时保留快捷 SSH 按钮）。

### 3.3 RustDesk 内部直连与免二次配置认证
在 `DirectDesk` 的 `src/directlink/` 胶水层实现无感闭环：
1. **被控端自动接管**：
   * 用户在 DirectDesk 开启「允许被 DirectLink 同网设备控制」后，RustDesk 内部自动确保直接 IP 服务仅绑定在 **`127.0.0.1:<internal_port>`**（不暴露到 `0.0.0.0`），并通知 `DirectLinkRuntime` 将 `<internal_port>`（TCP+UDP）加入 EasyTier 白名单；关闭时立即恢复 `["0"]` 并提供「强制断开现有会话」。
2. **双模式认证（安全与顺手兼得）**：
   * **模式 A（默认安全模式，适合朋友/访客）**：发起连接时沿用 RustDesk 原生弹窗「点击接受」或输入主机访问密码；
   * **模式 B（同网信任设备免密模式，适合个人多机）**：用户在被控端显式开启「信任当前私有网配对设备」后，由 `DirectLinkRuntime` 通过受密钥 HMAC 保护的虚拟网内控制信道自动完成一次性会话授权或托管强随机访问令牌（绝不走明文、绝不落盘普通日志），点击设备卡片直接弹出桌面。
3. **主控端单窗口直开**：
   * 点击 DirectLink 设备列表里的「远程桌面」→ `DirectLinkRuntime.ensure_forward(peer_id, "rustdesk")` 返回稳定 `127.0.0.1:<stable_port>` → 直接调用 RustDesk 内部 `open_session("127.0.0.1:<stable_port>")`，在**当前应用的新标签页/窗口**打开满血远程桌面。

### 3.4 多模式信令与跨公网开箱即用（已定案：双跨公网选项并存）
在配对创建页与设置页清晰呈现 3 种模式（避免用户困惑「为什么 P2P 要填中继」）：
* **仅局域网直连（免服务器）**：同一 Wi-Fi 下靠 UDP `41109` HMAC 广播自动发现；
* **社区公共打洞信令（免服务器跨公网）**：提供可勾选的 EasyTier 社区公共信令预设列表，界面明确提示「仅用于开场 NAT 打洞撮合，数据全程端到端加密并优先 P2P 直连」（M0 需实测确认客户端 `private_mode` 与社区公共节点的兼容行为）；
* **自建 / 自营信令中继（推荐长期主力 & 团队内测）**：支持填写自己的 `wss://` / `ws://` 中继地址，并配套 `deploy/relay/docker-compose.yml` 提供「纯私有模式」与「限流白名单撮合模式」两种配置模板（注：公开仓库源码严禁硬编码作者私人服务器 IP，发行构建时可选通过外部配置/环境变量注入运营节点预设）。

---

## 4. 分阶段迭代计划（Milestones for Codex）

> **执行原则**：严格按 **M0 → M1 → M2 → M3 → M4 → M5** 分轮推进，每轮验收全部绿灯再进入下一轮。

### M0：三大可行性验证与基线锁定（Spike，最关键！）
* **目标**：在写任何整合业务代码前，把最容易卡死的三大外部依赖全部跑通并锁死基线。
* **核心任务**：
  1. **M0.1 去除 Windows `Packet.dll` / Npcap 依赖**：
     * 检出 EasyTier `v2.6.4` 源码，排查并裁剪引入 `Packet.dll` 的依赖，编译 Windows Zero-TUN 最小化 `easytier-core.exe`（或嵌入式 crate）；
     * 验证 PE 导入表对 `Packet.dll` / `wpcap.dll` 为 **0 引用**，并在**未装 Npcap 的 GitHub Windows runner** 上通过 Zero-TUN + P0 归零重连 + ACL 白名单实测；
  2. **M0.2 公共信令兼容性验证**：
     * 验证客户端 `private_mode` 配置连接外部共享 EasyTier 中继节点时是否可正常握手并完成 UDP P2P 打洞，形成明确配置规范；
  3. **M0.3 RustDesk 锁定版本三端基线构建**：
     * 选定并锁定一个最新的 RustDesk 稳定 Release Tag，搭建 `DirectDesk` 仓库骨架与带缓存（`vcpkg` + Cargo + Flutter）的最小 GitHub Actions 构建验证；
  4. 输出架构决策文档 `docs/ADR-002-rustdesk-integration-and-zero-npcap.md`。
* **验收标准（DoD）**：
  * 产出的 Windows EasyTier 二进制确认 **0 `Packet.dll` 导入**，且在无 Npcap 的 Windows CI 上通过全套传输与 P0 归零测试；
  * `DirectDesk` 未改造基线在至少 Linux 本地与 GitHub Actions（Win/macOS/Linux）成功编译通过。

### M1：在 `DirectLink` 仓完成 `directlink-bridge` 与核心补强
* **目标**：先把现有轻量仓库打磨成干净的嵌入式库，保持快速迭代优势。
* **核心任务**：
  1. 在 `DirectLink` 新增 `crates/directlink-bridge`，封装 `DirectLinkRuntime` 统一异步/线程安全接口与状态事件流；
  2. 实现 **稳定本地端口分配池**（持久化 `(peer_id, service) -> port`，保留 P0 `127.0.0.1:0` 锚点）；
  3. 实现 **`leave_network`**（完整清理配置、Keyring、规则与活跃转发）及 **按设备保存 SSH 用户名**；
  4. 新增可选 **同网设备认证元数据信道**（HMAC + 仅虚拟网回环，供 M4 信任设备免密授权使用）；
  5. 为所有新增能力补齐单元测试、P0 归零回归测试与 `clippy -D warnings`。
* **验收标准（DoD）**：
  * `DirectLink` 仓库三端 `ci.yml` 全绿，打核心库版本 Tag（如 `core-v0.2.0`）供 `DirectDesk` 锁定引用。

### M2：`DirectDesk` 后端集成（`librustdesk` + `DirectLinkRuntime` 闭环）
* **目标**：在 RustDesk Rust 后端完成网络隧道、被控监听、白名单、代理协同与诊断的端到端接入。
* **核心任务**：
  1. 在 `DirectDesk` 的 `Cargo.toml` 锁定引入 `directlink-bridge` / `directlink-core` / `directlink-platform`（及 M0 产出的无 Npcap EasyTier）；
  2. 新增 `src/directlink/` 独立模块（尽量不散改 RustDesk 原有核心文件）：
     * 托管 `DirectLinkRuntime` 生命周期，随主程序/后台服务启停，退出零僵尸进程；
     * 被控侧自动把 RustDesk 直接 IP 监听绑定在 `127.0.0.1:<port>` 并与 EasyTier 白名单联动；
     * 主控侧提供 `connect_directlink_peer(peer_id)`，自动分配稳定本地端口并拉起 RustDesk 原生会话；
     * 接入 `proxy_guard`（Clash/Mihomo TUN 自动排除）、`pba_tuner`、`discovery` 与四层 `diagnostics`；
  3. 暴露 `flutter_rust_bridge` API 给 Flutter UI 层。
* **验收标准（DoD）**：
  * 后端单元测试 + 集成测试通过；
  * 双机验证：无需单独安装任何外部软件、无需手动开启 RustDesk Direct IP，通过 `DirectDesk` 内部调用即可建立 P2P 隧道并完成 RustDesk 真实画面会话 + 撤销暴露阻断新连接。

### M3：Flutter 单窗口一体化 UI 融合
* **目标**：在 RustDesk Flutter 界面里无缝融合 DirectLink 的全部交互，做到「打开一个软件全搞定」。
* **核心任务**：
  1. 首页新增 **「DirectLink 私有网」** 视图/标签页：
     * 设备卡片展示设备名、OS、链路徽章（`局域网` / `P2P 直连` / `中继`）、实时延迟与丢包；
     * 点击卡片直接在同一应用内打开 RustDesk 远程桌面（并保留可选快捷 SSH 按钮）；
     * 本机受控开关（默认关闭，开启即同步白名单；提供「强制断开现有会话」）；
  2. 配对入网向导：
     * 支持创建私有网络（可选：仅局域网 / 公共打洞信令 / 自建私有中继）、二维码展示、复制配对码（含敏感剪贴板标记 + 30 秒自动清空）、粘贴加入、**退出并切换网络**；
  3. 设置页集成 **网络协同面板**：
     * Clash Verge / Mihomo TUN 实时状态与当前排除列表（紧凑开关样式）、自定义直连 CIDR、`bind_device` 开关、CGNAT PBA 4 区块探测状态、LAN/校内 UPnP 开关；
  4. 内置 **「网络诊断」页**：
     * 一键四层体检（网关抖动 + Win11 无定位 Wi-Fi 频段/RSSI + Mihomo 区分代理命中与 `DIRECT` 直出 + 中继延迟 + 隧道状态）与 **一键导出 100% 脱敏 `.md` / `.json` 报告**。
* **验收标准（DoD）**：
  * `flutter analyze`、`flutter test` 与前端构建全绿；
  * 完整走通「未配对 → 配对入网 → 一键进入远程桌面 → 查看代理协同与诊断 → 导出脱敏报告 → 退出切换网络 → 退出软件零残留」全部交互闭环。

### M4：无人值守后台服务、切网自愈与双模式认证
* **目标**：打磨到可以替代主力远控日常使用的稳定性。
* **核心任务**：
  1. 统一后台服务生命周期：Windows Service（锁屏/UAC 界面可被控）、macOS LaunchDaemon、Linux `systemd`（支持零权限 Zero-TUN 与可选 `--kernel-tun` 旁路安装）；
  2. 实现 **休眠唤醒 / 切换 Wi-Fi（如校园网 ↔ 家里 5 GHz）自动恢复**：自动重检 Mihomo 排除列表、清理失效 LAN connector、恢复在线并保持稳定端口映射；
  3. 落地 **双模式认证**：默认弹窗确认/密码模式 + 可选「信任当前私有网设备免密直连」模式（严格限于本私有网内已认证节点，带明确安全提示与一键关闭）。
* **验收标准（DoD）**：
  * 实测切换 Wi-Fi 与锁屏状态下恢复连接正常、代理排除不丢失；
  * 认证模式切换有清晰安全边界，无明文密钥写入日志或普通配置文件。

### M5：三端单安装包发布、真机终验与 AGPL-3.0 开源收官
* **目标**：交付可发给任何朋友「下载 1 个包就能跨公网直连」的正式版 **`DirectDesk v0.1.0`**。
* **核心任务**：
  1. 完善 GitHub Actions `ci.yml` 与 `release.yml`，产出三端单一安装包 + `SHA256SUMS.txt`：
     * Windows：单 `.msi` / `.exe`（**无需单独装 Npcap、无需装 RustDesk**）；
     * macOS：`.dmg`（arm64 + x64）；
     * Linux：`.deb` / `.AppImage` + 无头端工具；
  2. 真机全链路验收：
     * **干净 Windows 11（验证零 `Packet.dll` 导入）+ Clash Verge 2.5.10 TUN**，在家里 5 GHz Wi-Fi ↔ 学校 `ubu-r`（CGNAT + Clash Meta TUN）实测跨公网 P2P 打洞（目标 `~7~15 ms`）+ 60fps 硬件加速远程桌面 + 文件传输 + 断连重连 + 诊断脱敏导出 + 退出零残留；
     * 同步在 macOS / Linux 实机或 CI 验证安装与互控；
  3. 开源合规收尾：
     * `LICENSE`（**AGPL-3.0**）、`THIRD_PARTY_NOTICES.md`（完整列明 RustDesk AGPL-3.0、EasyTier LGPL-3.0、DirectLink Apache-2.0 及上游源码对应关系）、双语 `README.md`、`SECURITY.md`；
     * `Gitleaks` 与 `actionlint` 全仓库扫描零命中。

---

## 5. 给 Codex 的执行红线（必须严格遵守）

1. **最小侵入 RustDesk 上游**：所有新增后端逻辑必须封装在 `src/directlink/`，前端封装在 `flutter/lib/directlink/`，严禁大面积魔改 RustDesk 音视频编解码与底层渲染代码。
2. **安全与隐私铁律**：
   * 严禁在仓库、测试、日志中写入真实公网 IP、私人域名、真实密钥或密码（示例统一使用 `198.51.100.10` / `relay.example.com`）；
   * 严禁把 `network_secret` 或授权令牌放进命令行参数，必须走受限文件 `-c` + 系统 Keyring；
   * 严禁关闭用户的 Clash/Mihomo TUN，严禁擅自重启用户网卡，清理测试进程仅按自身 PID/句柄操作，严禁打印宿主机无关进程命令行。
3. **跨平台真机回归防回退**：
   * 必须延续 `DirectLink v0.1.0` 已建立的全部关键回归测试：P0 `add -> echo -> remove-to-zero -> add -> echo`、P1 副网卡/系统路由出口、P1 `±180s` LAN 钟差、P2 Win11 无定位 Wi-Fi 回退、P3 Clash Verge `verge-mihomo-*` 管道多凭据去重与代理/DIRECT 分离、100% 脱敏报告检查。

---

## 6. 给用户的 Codex 分轮执行指令（建议按轮验收）

1. **第 1 轮（M0 可行性验证，先攻克免 Npcap 与 RustDesk 基线构建）**：
   ```text
   请阅读 directdesk_route1_plan.md，先只执行 M0（三大可行性验证）：
   1. 检出 EasyTier v2.6.4 源码，定位 Windows 产物引入 Packet.dll 的具体 crate/feature，尝试按 Zero-TUN 最小特性裁剪编译，验证 Windows 产物 PE 导入表对 Packet.dll/wpcap.dll 为 0 引用，并在无 Npcap 环境下通过 Zero-TUN + P0 转发归零重连 + ACL 白名单验证；
   2. 验证客户端连接共享公共 EasyTier 信令节点时 private_mode 的兼容行为；
   3. 选定并锁定最新稳定 RustDesk Release Tag，验证 Linux 本地与 GitHub Actions（Win/macOS/Linux）未改基线构建方案；
   4. 将实测证据、编译命令与决策写入 docs/ADR-002-rustdesk-integration-and-zero-npcap.md。
   ```
2. **第 2 轮（M1 升级现有 `DirectLink` 核心仓）**：`"基于 ADR-002 执行 M1：在现有 DirectLink 仓库实现 crates/directlink-bridge、稳定本地端口池、leave_network、按设备 SSH 用户名和虚拟网认证元数据信道，跑通三端 ci.yml 并打核心库标签。"`
3. **第 3 轮（M2 RustDesk 后端集成）**：`"执行 M2：在 DirectDesk 的 librustdesk 中新增 src/directlink/ 接入 directlink-bridge，实现被控端 127.0.0.1 自动监听与白名单联动、主控端稳定端口直连会话、代理共存、PBA 与四层诊断，并完成端到端双机测试。"`
4. **第 4 轮（M3 Flutter 单窗口 UI 融合）**：`"执行 M3：在 DirectDesk Flutter 前端新增 DirectLink 设备列表、配对/退出向导、代理协同/加速设置与四层网络诊断导出页，通过 flutter analyze/test 与全流程交互验收。"`
5. **第 5 轮（M4 后台服务与双模式认证）**：`"执行 M4：统一三端无人值守后台服务与切网/休眠自愈逻辑，实现默认密码确认 + 可选同网信任免密双模式认证并补齐测试。"`
6. **第 6 轮（M5 三端单包发布与开源收尾）**：`"执行 M5：完善三端 release.yml 产出免 Npcap 单安装包与 SHA256SUMS.txt，补齐 AGPL-3.0/第三方声明/双语 README/SECURITY.md，通过 actionlint 与 gitleaks 零命中后发预发布版进行真机终验。"`
