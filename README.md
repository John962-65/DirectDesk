# DirectDesk

DirectDesk 将 RustDesk 的原生远程桌面和 DirectLink 私有网络放在同一个窗口。输入对方的设备 ID 即可请求远控。常用设备还可以配对，点击设备卡片发起私网远控或 SSH。桌面安装包已包含 EasyTier 2.6.4 和 RustDesk 1.5.4。项目以 AGPL-3.0 发布。[下载](https://github.com/John962-65/DirectDesk/releases) · [安全模型](SECURITY.md) · [第三方许可](THIRD_PARTY_NOTICES.md)

## 中文

### 安装

从同一个 Release 下载适合本机的一个安装包和 `SHA256SUMS.txt`。可用 `sha256sum <文件>`、macOS 的 `shasum -a 256 <文件>` 或 PowerShell 的 `Get-FileHash <文件> -Algorithm SHA256` 核对清单中的对应行。

| 平台 | 安装方法 |
| --- | --- |
| Windows 10/11 x64 | 运行 `windows-x64.exe` 或 `windows-x64.msi`，二选一。EXE 内含完整 MSI。两个安装包均内置远控客户端以及裁剪的 Zero-TUN Sidecar，免装 RustDesk、Npcap 或 WinPcap。 |
| macOS | Apple 芯片选 `macos-arm64.dmg`，Intel 选 `macos-x64.dmg`。打开 DMG，将 DirectDesk 拖入「应用程序」。当前构建使用本地 ad-hoc 签名，尚无 Developer ID 签名和公证。若首次打开被隔离属性阻止，先核对摘要，再运行 `xattr -cr /Applications/DirectDesk.app`，仅对这份应用操作。按系统提示授予屏幕录制及辅助功能权限。 |
| Linux x64 | Debian/Ubuntu 用 `sudo apt install ./DirectDesk-<版本>-linux-x64.deb`。该包提供 DirectDesk 菜单入口和 `directdesk.service`。在有 GTK 3、X11、PulseAudio 和 GStreamer 的 x64 桌面上，可给 `.AppImage` 加执行权限后直接运行。AppImage 使用宿主桌面库，构建基线为 Ubuntu 22.04。 |
| 无图形界面的 Linux x64 | 解压 `linux-x64-headless.tar.gz`，进入 `directdesk-headless/`。该包提供隧道服务端、锁定的 Sidecar 和 systemd 安装脚本。先运行下面的预览命令。 |

```sh
./install-linux.sh --dry-run --bin-dir ./bin --sidecar-dir ./sidecar
sudo ./install-linux.sh --bin-dir ./bin --sidecar-dir ./sidecar --invite-file /path/to/private-invite
```

邀请文件须由其所有者保存在私有目录中，权限为 `0600`。省略 `--invite-file` 会创建独立网络。无头包使用专用 `directlink` 账户和 `directlink.service`，可用 `sudo ./install-linux.sh --uninstall` 移除它管理的服务和配置。需要捕获真实桌面时，请安装桌面包并配置可用的图形会话。

### 与原版 RustDesk 同时使用

两款应用各自管理后台服务、密码和配置。原版 RustDesk 可继续使用 TCP 21118 和 UDP 21119。DirectDesk 在「允许被 DirectLink 同网控制」开启时默认只监听本机回环地址的 21128 端口，使用 DirectLink 的 UDP 41109 做局域网发现。

从使用 21118 的旧版升级时，请同时更新主控端和被控端。首次启动会自动迁移默认端口，保留配对关系、受控开关和已分配的本地转发端口。使用自定义端口的设备需保持两端配置一致。

### 通过设备 ID 连接

在被控端复制「本机 ID」，在主控端的「设备」页输入对方 ID，按回车或点「连接」。按被控端的安全设置等待对方确认或输入访问密码。两端需使用同一套 RustDesk ID 服务。有连接记录时，点输入框内的时钟图标，从「最近连接」选择设备即可再次发起连接。「主页」也提供 ID 连接入口，启用临时密码时可在那里查看。

「设备」页会在同一窗口打开远控标签。访客可以直接用 ID 请求连接，无需交换配对码。两端都升级后，若已在同一私有网、对端开启受控且存在局域网或 P2P 直连，客户端会在登录前复核 ID 与公钥并切换到私网。已登记的设备可按被控端的信任设置免密登录。在会话中再次输入相同 ID，或点击已切到私网的对应设备卡片，可回到现有标签。

访客使用 ID 连接时，如果原生 UDP 和 TCP 打洞同时进行，先建立的加密中继会为直连留出最多 400 毫秒。直连只要在这段时间内完成加密握手并证明是同一台设备，就可优先使用。若直连超时或校验失败，继续通过已有中继登录。强制中继设置优先。

登录时最多用 3 秒尝试私网连接。若桌面先通过 ID 中继打开，双方都支持会话切换时，DirectDesk 会在后台继续等候已配对设备的直连。它会复核对方身份，测量三次往返延迟，再通过候选线路试传一张当前桌面的关键帧。通过后，原标签页沿用本次登录，自动切到直连并释放原中继。取消登录或关闭最后一个会话后，后台自动回收临时转发，下次连接可复用原端口。

将鼠标悬停在标签页的「中继」徽章上，或打开远控工具栏的「显示质量监测」，可查看试连进度。「等待私网直连」表示当前仍在走 ID 中继。「直连延迟较高」显示三次往返的中位数。「画面传输较慢」表示关键帧及其回执耗时过长。试连失败时，原中继继续传输画面和操作，应用稍后重试。切换成功后显示当前隧道的协议、延迟和丢包。

标签页显示当前路径。私网显示「局域网」「P2P」或「中继」，悬停可查看协议和延迟。原生 ID 连接显示「直连」或「中继」。若私网验证失败、转发不可用、对端版本较旧或已设置强制中继，应用继续使用原生 ID 连接和认证流程。ID 服务无法连接时，可以直接点击已配对的设备卡片。需要限制远控只能走私网时，请使用设备卡片，并在原生安全设置中管理 ID 访问权限。

### 配对常用设备

1. 打开「DirectLink → 配对与网络」，在第一台设备创建网络。仅局域网模式使用本地发现。社区模式填写运营者开放的共享种子。自建模式填写自己管理的同网中继。
2. 将配对码私下传给第二台设备，在同一页面粘贴加入。二维码会在 60 秒后隐藏，剪贴板仍为原配对码时会在约 30 秒后清除。
3. 在被控设备上打开「允许被 DirectLink 同网控制」，在主控端点击在线设备卡片。首次连接使用原生 RustDesk 密码或本机确认。关闭受控开关会拒绝新连接，「强制断开」可终止已有会话。
4. 在「网络诊断」查看网关、Wi-Fi、代理、中继与隧道状态并导出脱敏报告。「退出并切换网络」会删除当前 DirectLink 配置和对应凭据。

设备卡片和远程桌面工具栏的「显示质量监测」会显示当前链路。直连时，徽章中的 UDP 或 TCP 表示 EasyTier 选中的底层连接。中继时，延迟为路由估算，缺少端到端丢包数据时显示「—」。质量监测还显示会话帧率、目标码率和协商的编码格式。操作响应还受采集、编解码和显示影响。

如果设备显示「等待直连」，说明已发现对端，当前模式只允许直连。打洞成功后即可打开桌面和 SSH。若两端无法直连且有可用的同网中继，可分别在「代理与加速 → 本机信令模式」选择「自建 / 自营中继」并填写地址。应用更改会重启本机隧道并断开现有会话，配对与信任设置会保留。后续邀请请重新复制配对码。

| 连接模式 | 信令与数据路径 |
| --- | --- |
| 仅局域网 | 无需服务器或种子。两端需要可直接互访的网络。 |
| 社区公共打洞 | 客户端保留 `private_mode=true` 和 `p2p_only=true`。公共种子帮助发现与打洞，业务流量端到端加密并仅走直连。无法打洞时连接可能失败。 |
| 自建/自营中继 | 客户端与中继使用同一私网身份，`private_mode=true`、`p2p_only=false`。能直连时走 P2P，直连受阻时可经自营中继。 |

使用自建中继时，Linux x64 版会在 UDP 持续无回包时加快探测。确认直连中断后，仍在进行的会话可以通过可用中继恢复。短暂丢包期间会优先保留原连接。实际恢复时间取决于两端版本和网络状况。

### 校园网直连

两台设备位于同一校园网、分别接入不同路由器时，在两端新版桌面客户端打开「代理与加速 → 校内 UPnP 加速」。路由器需要支持 UPnP IGD 且允许限时租约。每端从 41112–41127 选择一个空闲端口，映射 EasyTier 的 TCP 和 UDP 加密入口。旧 EasyTier 可继续使用 11010。两端通过已连通的私网交换经过认证的映射地址。设备卡显示「P2P 直连」时，远控流量走设备间链路。路由器显示「已映射」仅表示已取得本端租约。

自建模式可以先通过中继交换信息，再自动切到直连。社区仅直连模式需要先有可用的数据路径才能交换校内地址。Linux x64 开启「绑定出站网卡」后，IPv4 UDP 的 STUN 与打洞会优先使用活动物理出口。校园网隔离或出口防火墙可能阻止直连。

## English

DirectDesk combines the native RustDesk desktop session with a paired DirectLink private network. Connect by device ID or select a paired device to open a private session in the same window. Each desktop installer contains the application and both EasyTier processes. [Releases](https://github.com/John962-65/DirectDesk/releases)

**Install.** Compare the downloaded file's SHA-256 with its entry in the same release's `SHA256SUMS.txt`.

- **Windows x64** — choose the MSI or its offline EXE installer. The bundled Windows Sidecar uses Zero-TUN. RustDesk, Npcap and WinPcap require no separate installation.
- **macOS** — choose the Apple Silicon or Intel DMG and drag DirectDesk into Applications. These builds are ad-hoc signed and have no Developer ID notarization. If quarantine blocks the verified app, run `xattr -cr /Applications/DirectDesk.app`. Grant Screen Recording and Accessibility access when prompted.
- **Linux x64** — install the DEB with `sudo apt install ./DirectDesk-<version>-linux-x64.deb`, or mark the AppImage executable and launch it on a compatible GTK 3 desktop. The AppImage uses the host's desktop libraries, including X11, PulseAudio and GStreamer. The build baseline is Ubuntu 22.04.
- **Headless Linux** — extract the headless archive and run the two commands above from its top-level directory. The dry run previews its dedicated systemd tunnel unit. Joining takes an owner-only invite file. Omitting the invite creates a private network. The bundled `bin/directlinkd --help` lists CLI operations. Use the desktop package for graphical sessions.

**Running alongside RustDesk.** Each application has its own service, password and settings. Standalone RustDesk can keep TCP 21118 and UDP 21119. DirectDesk uses loopback port 21128 by default when incoming control is enabled, and DirectLink uses UDP 41109 for LAN discovery. Upgrade both ends together when moving from a build that used 21118. DirectDesk migrates the default port on startup and retains pairing, the control setting and stable local forwards. Keep custom ports consistent on both ends.

**Recovery.** In self-hosted mode, the Linux x64 package checks a stalled UDP link more frequently. If the link fails, an active session can recover over an available relay. Recovery time depends on both peers and the network.

**Campus connections.** In the desktop application, enable campus UPnP on both upgraded devices behind separate routers. Each IGD must allow temporary mappings. DirectDesk chooses one available TCP and UDP port in 41112–41127 for EasyTier. It exchanges signed endpoint information over the existing overlay. A self-hosted relay can bootstrap this exchange. Community P2P-only mode requires an existing direct path. Check the selected path on the peer card. A local lease alone cannot guarantee peer reachability. On Linux x64 the outbound device setting also applies to IPv4 UDP STUN and hole punching.

**Connect by ID.** Copy the remote device's ID from the Devices tab, enter it on your computer and press Enter. The host can approve the request or require a password. Both devices need the same RustDesk ID service. Use the history icon inside the ID field to reopen a recent device. The Home tab also provides ID access and shows the temporary password when enabled. Pairing is optional. The Devices tab opens a session in the same window. When both updated devices share a private network and the host allows incoming control, DirectDesk can switch to a direct LAN or P2P route before login. It checks the same ID and signing key on both connections. Previously pinned controllers may then use trusted access. Entering the same ID or selecting its matched card returns to the open session.

**Guest connections.** When native UDP and TCP attempts run together, an encrypted relay that finishes first allows up to 400 ms for the other attempt to establish a direct connection to the same verified host. If it fails or takes longer, login proceeds on the ready relay. Forced relay takes precedence.

DirectDesk tries the private path for up to three seconds before login. If the first frame arrives over an ID relay, two compatible peers can still switch to an available paired LAN or P2P path in the same tab. The controller verifies the host again. The host measures three round trips and sends a copy of a fresh keyframe over the candidate path. The relay carries input and video throughout the trial. It closes on a successful switch, preserving the existing login. A slow trial or missing frame keeps the relay active and schedules a retry. Hover over the relay badge to see the trial status. **Show quality monitor** distinguishes the trial latency and video delivery time from the current connection metrics.

Cancelling login or closing the last session releases the temporary forward while preserving the port preference for next time. The tab reports the active path. A failed private check, an unavailable forward, a legacy host or a force-relay setting keeps the native ID session and its normal authentication. Native ID connections may use a relay. Use the paired device card to connect independently of the ID service or to restrict a request to the overlay.

**Pair and connect.** On the first device, open the DirectLink pairing page and create a network. Choose **LAN only** for server-free discovery. **Community signaling** uses a shared seed to help establish an encrypted peer-to-peer path (`private_mode=true`, `p2p_only=true`). **Self-hosted relay** uses a seed with the same network identity and permits relay fallback (`private_mode=true`, `p2p_only=false`). Deliver the invite privately and paste it on the second device. Enable incoming DirectLink control on the destination, then select its card on the controller. Native password or local approval is the default. In Settings you can revoke access, force-disconnect established sessions and leave the network. Diagnostics exports a redacted Markdown or JSON report.

The device card and **Show quality monitor** display the selected EasyTier carrier on direct paths. Relayed latency is a routing estimate. A dash indicates unavailable measurements, including end-to-end relay loss. The monitor also shows FPS, target bitrate and the codec negotiated by both endpoints.

**Waiting for direct connection** means discovery succeeded and the current policy requires a direct route. Desktop and SSH become available once that route forms. To allow fallback through your own relay, edit the local signaling mode under **Proxy and acceleration** on each device. Applying the change restarts the local tunnel and disconnects active sessions. Pairing and trust settings are retained. Copy a fresh invite for new devices.

## Source and releases

The source button in the DirectLink sidebar opens the release build's Git revision. Clone that revision recursively to obtain the RustDesk and DirectLink sources and apply the checked-in overlays. Rust 1.89.0 and the Cargo lockfile are shared across the desktop targets. The native jobs generate FRB with Flutter 3.22.3 and build the desktop bundle with Flutter 3.24.5. [Build and release steps](docs/releasing.md) · [Integration decisions](docs/ADR-003-directdesk-m2-embedded-runtime.md) · [Project plan](docs/directdesk_route1_plan.md) · [AGPL-3.0](LICENSE)
