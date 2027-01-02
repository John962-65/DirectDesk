# DirectDesk

DirectDesk 将 RustDesk 的原生远程桌面和 DirectLink 私有网络放在同一个窗口。输入对方的设备 ID 即可请求远控。常用设备还可以配对，点击设备卡片发起私网远控或 SSH。桌面安装包已包含 EasyTier 2.6.4 和 RustDesk 1.5.4。项目以 AGPL-3.0 发布。[下载](https://github.com/John962-65/DirectDesk/releases) · [安全模型](SECURITY.md) · [第三方许可](THIRD_PARTY_NOTICES.md)

## 中文

本分支的 Windows、Linux 和 macOS 桌面客户端使用 Rust、eframe 和 egui。界面直接调用进程内的远控引擎，视频帧通过共享缓冲区交给 OpenGL。Android 和 iOS 沿用 Flutter。构建入口和验证命令见[构建文档](docs/releasing.md)。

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

### 自配 ID 服务器与中继

两端打开 **代理与加速 → ID 服务器与中继 → 自定义 ID 与中继**。输入同一套 RustDesk 兼容的 ID 服务器（hbbs）、中继（hbbr）和服务端的签名公钥（id_ed25519.pub）。地址使用域名或 IP 加端口，例如 `id.example.org:21116` 和 `relay.example.org:21117`。IPv6 地址需加方括号。中继留空时，被控端默认使用 ID 端口加一，主控端采用会话协商的中继地址。只更换中继时保留原 ID 地址和公钥。

桌面端可以用逗号分隔最多 6 个中继地址。直连打洞独立进行。需要中继时，程序并发测试 TCP 连接，优先选用先成功的节点，结果缓存 15 秒。如果被控端已接入列表内的节点，主控端优先连接该节点。连接失败或迟迟没有响应时，主控端会尝试其他候选节点，通过 ID 服务协调双方接入同一节点。使用应用内代理或 WebSocket 时按配置顺序选择。

保存后请在两端重启 DirectDesk 客户端和后台服务，或重启设备。重新核对本机 ID。应用继续优先尝试直连。可点 **恢复默认配置** 后再次重启。切换签名公钥会切换已保存的设备和登录信息。私网配对使用单独的信令设置。

### 通过设备 ID 连接

1. 在被控电脑的「远程控制」首页复制「本机 ID」，把它发给对方。两端需使用同一套 RustDesk ID 服务。
2. 在主控电脑的「输入对方 ID」中输入或粘贴设备 ID，按回车或点「连接」。被控端按设置点击确认，或由主控端输入访问密码。访客无需先配对。
3. 如果使用一次性密码，点击「显示」即可查看，15 秒后自动遮挡。前往「安全与访问 → ID 访问」管理验证方式。
4. 远控会话在同一窗口的新标签页打开。下次可点「最近连接」中的设备，连接前核对设备 ID。文件传输、摄像头、终端、TCP 隧道和请求对方确认可从「更多方式」菜单选择。

两端都升级后，若已在同一私有网、对端开启受控且存在局域网或 P2P 直连，客户端会在登录前复核 ID 与公钥并切换到私网。已登记的设备可按被控端的信任设置免密登录。在会话中再次输入相同 ID，或点击已切到私网的对应设备卡片，可回到现有标签。

访客使用 ID 连接时，如果原生 UDP 和 TCP 打洞同时进行，先建立的加密中继会为直连留出最多 400 毫秒。直连只要在这段时间内完成加密握手并证明是同一台设备，就可优先使用。若直连超时或校验失败，继续通过已有中继登录。强制中继设置优先。

新版访客通过 ID 登录后，若首帧来自中继，双方启用 WebRTC 且允许直连时，DirectDesk 会在原会话中再次尝试 UDP 打洞。普通「连接」支持输入密码或由对方点击接受。选择「更多方式 → 请求对方确认」时，需先由对方接受，收到首帧后才会尝试访客直连。试连期间可以继续操作，成功后标签显示「直连」。两端都需升级。严格的 NAT、UDP 封锁或候选线路质量差时，会继续使用中继。

**直连后掉线怎么办？** 两端都支持线路恢复时，访客从加密 TCP 中继切到 WebRTC 或 TCP 直连后，画面和输入走直连，原中继保持待命。若直连停顿，或连续三次实测中继明显更快，应用会在原标签页恢复中继画面，补送尚未确认的操作，再试直连。单独失去备用中继时仍可继续使用直连。两条线路同时失效时需要重新连接。

**弱网下如何减少卡顿？** 双方会短暂等待乱序数据，再请求补发缺失的包。近期出现丢包时，发送端还会给密集数据加纠错包，帮助接收端在本地恢复单个丢包。

双方支持增量协商时，每发现一条候选线路就立即交换。新版会在已认证的桌面会话内测量最多三次往返时间，协调双方同时向已交换的公网 UDP 端口发包。两台设备的系统时间可以不同。

STUN 丢包后会用同一个本地端口重试。主控端按实测往返时间选择线路，交替检查 IPv4 和 IPv6。延迟落在相同的 5 毫秒区间时优先 IPv6。多网卡设备会优先通告系统为直连选用的 IPv4 地址和最多三个不同 /64 前缀的公网 IPv6 地址，避免虚拟网卡占满名额。若尚未连通，双方会在四个 UDP 端口区段各尝试两轮。第二轮换用新的本地端口，优先选择已经观察到不同公网出口的 STUN 服务器。有多个备用公网出口时，第二轮会分散尝试。若出口相同，则优先切换服务器 IP。每个套接字最多使用四个本地配置的 STUN 地址。若运营商只改写 STUN 的端口，双方还会各通告一次本机已绑定的高位端口，尝试从同一个公网地址接收连接。若首选线路通过小包检测后握手失败，双栈设备可单独尝试 IPv6 或 IPv4 映射。与旧版协商时仍可交换完整的线路信息。只要试连还在进行，当前桌面和输入就继续走中继。

三个不同的 STUN 地址都响应时，DirectDesk 会用同一 UDP 套接字观察端口分配规律。若出口地址一致、连续两次端口变化的步长相同，客户端会尝试下一端口，也能容忍一次跳号或相邻端口偏差。若只有两个地址响应，客户端会换一个本地端口重复观测，核对出口和分配规律。

当一侧端口稳定、另一侧随机变化时，两端升级后可在已授权的 ID 会话内协商短时 UDP 候选。常规直连优先。选中可用通道或试连结束时自动释放多余套接字。双方端口都在变化时，应用会依据本次观测区分集中、分段和大范围分配，协同尝试复用各自通告的一个公网映射。

双方在「代理与加速 → ID 直连」允许 TCP 打洞和 WebRTC 时，应用会协调两台电脑同时向对方发起 TCP 连接。如果有公网 IPv6 地址，即使 UDP 受限也可以尝试 IPv6 TCP。IPv4 先尝试保留源端口的路径。两端升级后，若至少一端的 TCP 端口被改写，应用还能用各自 ID 服务器观测到的高位端口再试一次。这条路径适用于路由器对不同目标复用同一映射的网络。自建 ID 服务需要允许客户端访问其 TCP NAT 测试端口，通常是 ID 端口减一。

TCP 和 UDP 都要通过身份、延迟和新画面校验。若两端对每个目标分别随机分配端口、严格过滤回包，且没有可用的 IPv6 或路由器映射，通常仍需中继。

双方都升级后，「代理与加速 → ID 直连 → 局域网和上级私网直连」默认开启。当两台路由器位于同一上级私网且支持查询 WAN 地址时，DirectDesk 可用原有 UDP 端口尝试校内直连。即使公网 STUN 没有回应，也能尝试复用通往路由器的本机 UDP 端口。双方须允许局域网发现。任一端关闭该选项即可停用这条路径。

在 Windows 和 Linux 上，若你还开启了「直连优先使用出口网卡」，DirectDesk 可在登录后只读查询路由器的公网 IPv4 地址，通过加密会话告诉对端，并尝试复用已经通告的 UDP 源端口。如果外部 UDP 和 STUN 受限，双方还可用已通告的高位端口尝试 TCP 同时打开。路由器需要保留相应的源端口。查询优先用 UPnP，失败时尝试 NAT-PMP。

严格 NAT 或手机热点下，建议双方都升级桌面端。在你管理的路由器一侧开启「代理与加速 → ID 直连 → 允许 ID 会话临时映射 UDP 端口（UPnP / PCP / NAT-PMP）」。此项默认关闭，需要允许局域网发现。完成登录后，若普通打洞仍在尝试，DirectDesk 可向默认网关申请一个临时 UDP 端口。任意一端获得可达映射都有机会直连。仅当前会话的 ICE 套接字接收流量，对端仍须通过身份和画面校验。关闭选项或断开会话时，应用会请求释放映射。

路由器通过 UPnP IGD 报告公网 IPv4 地址时，应用先检查端口归属再申请短租约。若没有公网 IGD 地址，应用会向同一网关尝试 PCP。PCP 无响应时会用原套接字重试一次。只有网关明确回复不支持 PCP 版本，应用才会改用 NAT-PMP 请求短租约。只有网关支持 PCP 并能取得可达的公网映射时，才可能跨越上层运营商 NAT。双方都随机改写端口、没有可达映射或 IPv6 直连路径时，桌面继续走中继。

如果工具栏显示「此设备已设置强制中继」，在主控端点击「恢复自动选路」。这会清除当前 ID 服务下这台设备的强制中继偏好。画面和操作继续经过原会话，双方在后台试测直连。后续从首页或「最近连接」进入时自动选路。应用代理、WebSocket 和会话限制仍然生效。

如果一直显示「中继」，查看工具栏的延迟和试连结果。没有公网映射时，检查对应一端的 UDP 连通性。「已有映射，直连未通」表示双方都获得了地址，数据还没打通。如果使用了多张网卡或 VPN，请在两端检查「代理与加速 → ID 直连」中的出口网卡选项。「直连延迟较高」会显示试测的往返时间。首次试测太慢时，下一轮会单独尝试 IPv4 公网映射，避免虚拟网卡等较慢的路径反复抢先。后续试测会恢复全部候选线路。直连成功后核对标签页和实际操作延迟。

Windows 和 Linux 用户使用系统 TUN 时，可在「代理与加速 → ID 直连」下选择「直连优先使用出口网卡」。该选项默认关闭，开启后 IPv4 STUN 探测和由此建立的直连可能绕过系统 TUN。Windows 仅在检测到唯一可用的有线或无线 IPv4 网关时指定出口。Linux 选择可用的默认网关，已开启「代理协同」和「绑定出站网卡」的私网设备沿用原有策略。显式应用代理和强制中继优先。

登录时最多用 3 秒尝试私网连接。若桌面先通过 ID 中继打开，双方都支持会话切换时，DirectDesk 会在后台继续等候已配对设备的直连。它会复核对方身份，测量三次往返延迟，再通过候选线路试传一张当前桌面的关键帧。通过后，原标签页沿用本次登录，自动切到直连并释放原中继。取消登录或关闭最后一个会话后，后台自动回收临时转发，下次连接可复用原端口。

远控工具栏显示当前线路、实时指标和试连进度。「等待私网直连」表示当前仍在走 ID 中继。「直连延迟较高」显示三次往返的中位数。「画面传输较慢」表示关键帧及其回执耗时过长。试连失败时，原中继继续传输画面和操作，应用稍后重试。切换成功后显示当前隧道的协议、延迟和丢包。

私网会话的工具栏显示「局域网」「P2P」或「中继」及协议和延迟。原生 ID 连接显示「直连」或「中继」。若私网验证失败、转发不可用、对端版本较旧或已设置强制中继，应用继续使用原生 ID 连接和认证流程。ID 服务无法连接时，可以直接点击已配对的设备卡片。需要限制远控只能走私网时，请使用设备卡片，并在原生安全设置中管理 ID 访问权限。

### 配对常用设备

1. 在第一台设备打开「配对与网络」，创建网络。仅局域网模式使用本地发现。社区模式填写运营者开放的共享种子。自建模式填写自己管理的同网中继。
2. 将配对码私下传给第二台设备，在同一页面粘贴加入。二维码会在 60 秒后隐藏，剪贴板仍为原配对码时会在约 30 秒后清除。
3. 在被控设备的「安全与访问」中打开「允许被 DirectLink 同网控制」。在主控端的「远程控制」或「我的设备」中点击设备卡片。首次连接使用原生 RustDesk 密码或本机确认。关闭受控开关会拒绝新连接，「强制断开」可终止已有会话。
4. 在「网络诊断」查看网关、Wi-Fi、代理、中继与隧道状态并导出脱敏报告。「退出并切换网络」会删除当前 DirectLink 配置和对应凭据。

首页最多展示四台已配对设备，优先显示可连接的设备。「我的设备」提供完整列表。点「SSH」启动终端，在「设备设置」里编辑 SSH 用户名。被控端可在「安全与访问 → 私网访问」中启用免密，再到「我的设备 → 设备设置」核对公钥，授权指定设备。

设备卡片和远程桌面工具栏会显示当前链路。直连时，徽章中的 UDP 或 TCP 表示 EasyTier 选中的底层连接。中继时，延迟为路由估算，缺少端到端丢包数据时显示「—」。远控工具栏还显示会话帧率、目标码率和协商的编码格式。操作响应还受采集、编解码和显示影响。

如果设备显示「等待直连」，说明已发现对端，当前模式只允许直连。打洞成功后即可打开桌面和 SSH。若两端无法直连且有可用的同网中继，可分别在「代理与加速 → 私网信令与传输」选择「自建 / 自营中继」并填写地址。应用更改会重启本机隧道并断开现有会话，配对与信任设置会保留。后续邀请请重新复制配对码。

| 连接模式 | 信令与数据路径 |
| --- | --- |
| 仅局域网 | 无需服务器或种子。两端需要可直接互访的网络。 |
| 社区公共打洞 | 客户端保留 `private_mode=true` 和 `p2p_only=true`。公共种子帮助发现与打洞，业务流量端到端加密并仅走直连。无法打洞时连接可能失败。 |
| 自建/自营中继 | 客户端与中继使用同一私网身份，`private_mode=true`、`p2p_only=false`。能直连时走 P2P，直连受阻时可经自营中继。 |

### 局域网独立跨屏

1. 两台电脑接入同一个局域网，可以一台用网线、一台用 Wi-Fi。分别在侧边栏打开 **鼠标跨屏**，启用开关。首次搜索持续两分钟，超时可点 **重新发现**。
2. 在接有鼠标的电脑上选择另一台，按实际摆放位置选左、右、上或下。核对两边显示的十位数字，一致时在 60 秒内分别确认。接收端将允许这台电脑移动鼠标、点击和拖动。
3. 两端都保留 **登录桌面后自动连接**，下次进入图形桌面后 DirectDesk 会最小化启动并自动连接。无需输入设备 ID、建立私网或打开远控画面。系统可能另行要求允许本地网络或鼠标权限。
4. 鼠标在选定边缘停留约 180 毫秒即可跨过去，沿接缝移回或按 **Esc** 返回。断网后释放键鼠，恢复同一网段后自动连接。可在任一端暂停或 **取消配对**。换控制方向或更换设备时，先在两端解除配对。
5. 想用同一套键鼠时，在两台电脑的 **鼠标跨屏** 页分别勾选 **键盘跟随鼠标**，各自在本机点 **允许键盘控制**。看到 **键鼠已联动** 后，把鼠标移到对方，点击目标输入框即可打字和用快捷键。键位由对方的键盘布局和输入法解释，控制端的 **Esc** 始终用于返回。锁屏、断线或撤销权限会释放本次控制按住的键。该权限默认关闭，确认后对此配对记忆。
6. 要传文件，在控制端按住文件拖向选定边缘，投放区出现后松手。也可以从任一端的 **鼠标跨屏 → 选择文件** 发起。核对文件名后点 **确认发送**。接收方在本机选择保存目录或点 **保存到下载目录**。Wayland 请使用文件选择按钮。单次最多 128 个普通文件，已有同名文件时需另选目录。文件选择和接收确认期间，共享键鼠暂停操作接收端，请用本机输入设备确认。
7. 互通剪贴板时，两台电脑都升级后，在 **鼠标跨屏 → 共享剪贴板** 分别用本机鼠标确认。看到 **剪贴板已共享** 后，在任一端复制文字或截图，在另一端按 Ctrl+V（macOS 用 ⌘V）粘贴。仅同步开启后新复制的内容。文字上限 1 MiB，截图每边最多 8192 像素且解码后的 RGBA 数据最多 64 MiB。
8. 在文件管理器复制普通文件，核对弹窗后点 **确认发送**，另一端点 **接收到剪贴板**。看到 **文件已就绪** 后，在目标文件夹粘贴。再次复制、关闭共享或断线会清理接收端的临时副本。需要保留时也可直接保存到目录。
9. 剪贴板共享默认关闭。两端同意后，仅对此配对自动恢复。复制的密码等隐私文本也可能同步，任何一端取消勾选即可停止。若一端仍为老版本，可继续使用鼠标跨屏和原有文件传输。

仅在可互访、允许广播的同一 IPv4 本地网段使用，防火墙需允许 DirectDesk 在受信任局域网使用 UDP 和 TCP 45471。访客网络的设备隔离可能阻止发现。每次连接一对电脑。macOS 需要辅助功能权限，Linux Wayland 需要桌面门户授权，系统可能在重新登录后再次询问。

### 远控会话中的鼠标跨屏与文件传输

两台电脑摆在一起时，先通过设备 ID 或私网设备卡片登录远程桌面。在远控工具栏选择 **鼠标跨屏**，指定远端屏幕的位置并开启。每次会话默认关闭，每次可控制一台电脑的一块显示器。

- 把鼠标移到指定的本机屏幕外边缘，停留约 180 毫秒。沿相邻边移回本机。四角各留出 24 像素，拖动远端窗口时先松开鼠标再跨回。切换到同一设备的文件标签可继续投放。切回首页、切换设备、断线或撤销控制权限会停止跨屏。远端连续约 3 秒没有响应时，鼠标自动返回本机。重连后请重新开启跨屏。
- Windows、macOS 和 Linux X11 上，把文件拖到所选屏幕边缘，停留约半秒，看到 DirectDesk 投放区后松开。远控窗口最小化时也能用。所有桌面端均可把文件拖到远控画面。文件窗口通过身份验证后，选择远端目录并点 **发送拖入的文件**，核对接收设备、目标目录和文件清单后确认。切换设备、重新连接或重新开启跨屏后，请重新拖入并确认。待选文件列表仅保存在本机内存，限同一台设备领取一次，90 秒后过期。
- 在远控工具栏打开 **剪贴板 → 双向同步文字和图片**。本机和远端可以互相复制文字、截图，再用 Ctrl+V 或 ⌘V 粘贴。只有当前远控标签同步新内容。连接前复制的内容可点 **发送本机文字或图片**。关闭同步后，粘贴使用远端现有内容。
- 两端升级后，在已加密的远控窗口开启 **剪贴板 → 双向文件剪贴板**。等待「文件剪贴板已连接」。在本机文件管理器复制文件，再在远端文件夹内按粘贴快捷键。反向操作时，在远控画面内选中文件并按复制快捷键，等「已复制到本机，可粘贴」后切回本机文件夹粘贴。Windows 和 Linux 使用 Ctrl+C / Ctrl+V，macOS 使用 ⌘C / ⌘V。
- 每次最多 128 个普通文件，合计 256 MiB。传输期间保持目标窗口聚焦。大文件若等待较久，请在文件到达后使用目标文件夹的右键粘贴。该功能需要键鼠、剪贴板和文件传输权限，限当前会话。切换标签、关闭共享或断线会清除临时副本，请先完成粘贴。
- 也可点工具栏的 **传输文件**，把本机文件拖入远端目录，或在本机文件管理器中复制后点 **粘贴文件**。每次最多 128 个普通文件。反向传输时选中远端文件，使用下载按钮。
- Windows、macOS 和 Linux X11 支持 **Esc** 返回与 **Shift** 加边缘打开文件传输。macOS 需要辅助功能权限。Linux Wayland 需要桌面支持并授权 InputCapture 和 EIS，仅申请鼠标权限。沿原边移回或静止 30 秒即可返回。缺少该接口时可用文件窗口传输，或登录 X11 桌面。相对鼠标模式与跨屏互斥。

### 调整显示

- 点 **全屏** 或按 **F11**。工具栏自动隐藏，鼠标移到顶部中央可唤回。点 **退出全屏** 或再按一次 **F11** 返回窗口。
- 在 **显示 → 本地缩放** 中选择适应窗口、原始大小（1∶1）、125% 或 150%。放大后可拖动滚动条查看边缘。鼠标滚轮仍交给远端应用。
- **显示 → 远端分辨率** 列出当前屏幕支持的模式，需要远端授予控制权限。更改会影响对方屏幕，标有「初始」的选项可切回原分辨率。最后一位控制端断开时，接收端会尝试恢复。部分显示器和桌面系统仅支持本地缩放。

### 弱网和画面流畅度

两端都使用新版 Linux x64、选择自建中继，且中继已经连通双方时，活跃的 UDP 直连连续三次探测超时会让会话暂时走中继。直连连续两次应答后，流量可回到原线路。隔离测试要求从模拟中断到解出新画面在 2 秒内。公网时延、丢包、拥塞和中继负载都会影响恢复速度。

在远控工具栏打开 **画质**，分别选择 **流畅、均衡、高画质** 和 **自动、15、30、60、90、120 FPS**。自动模式会结合硬件渲染和低延迟显示状态选择上限。直连时，支持的屏幕在 2560×1440 像素以内可请求 120 FPS，更高分辨率请求 60 FPS。中继时默认上限为 30 FPS，恢复直连后重新评估。手动帧率按设备保存。使用公共中继时，手动目标也受 30 FPS 上限约束。想用高刷屏时可先选 90 FPS，在持续移动窗口时对照「实际解码」与「提交绘制」，再尝试 120 FPS。网络拥塞、公共服务限制、显示刷新率、采集、编解码和绘制速度都会影响实际帧率。静止画面按需更新。

菜单内可查看实际解码与提交绘制帧率，以及排队、解码和等待绘制耗时。解码队列积压时，控制端会临时请求降低发送帧率，并在「画质」中显示请求上限。恢复流畅后上限逐步回升，已保存的目标帧率始终保留。H.264 和 H.265 硬件解码时，若已有更新的画面在等待，控制端可只解码参考帧，省去过期画面的读回。录屏时保留完整帧序列。「实际解码」包括成功解码的参考帧，「提交绘制」统计应用交给渲染器的新画面。支持的硬件解码路径可直接上传 NV12，渲染不可用时转为 RGBA。工具菜单可切换本机指针和远端光标样式。

在控制端打开 **代理与加速 → 低延迟显示**，可尝试缩短点击和拖动后等待画面的时间。应用默认根据当前图形驱动自动选择，支持手动覆盖。勾选或取消后，退出并重新打开主界面即可生效。开启后，主窗口会请求关闭垂直同步，显卡驱动或桌面合成器可能覆盖此设置。如果出现画面撕裂或功耗增加，可取消勾选后重新打开主界面。

**画质 → 真彩 4:4:4** 适合彩色文字、设计图和代码。开启后优先协商 VP9 或 AV1，请以菜单里的实际采样状态为准。关闭时恢复之前的编码偏好。Windows 被控端可在「代理与加速」调整 HDR 高光压缩，接收端以 SDR 显示。

**手柄** 仅在已加密且获得键鼠权限的当前会话中工作。Windows 主控端使用 XInput，Linux 和 macOS 主控端使用 SDL2。选择「映射为键盘」后可自定义 A、B、X、Y，左摇杆对应 WASD。原生手柄透传需要被控端已具备可用的 Windows ViGEmBus 或 Linux uinput 权限。两端使用新版时，按住按钮或摇杆可持续操作。切换标签、窗口失焦、拔出手柄或撤销权限会释放输入。中途断线后，被控端在最后一次更新的 700 毫秒后自动松键。

**虚拟显示器** 可在支持 IDD 的 Windows 被控端通过「显示」添加或移除。Linux 无显示器工作站可安装桌面包和 Xvfb、xauth、xrandr、D-Bus、桌面会话组件，以空闲账号运行 `directdesk --check-virtual-display 2560x1440@120` 验证模式，再用 `directdesk --virtual-display 2560x1440@120` 启动临时桌面。支持 720p60、1080p60/120、1440p60/120 和 4K60。虚拟屏刷新率与远控帧率分别协商。注销临时桌面即可结束该会话。

### 远程开机

目标电脑需接通电源，固件和有线网卡应支持并开启 Wake-on-LAN。先核对目标有线网卡的 MAC 地址。

- **同一局域网**。打开桌面端「我的设备 → 远程开机」，输入目标 MAC 并发送。无需先配对。
- **跨网**。目标电脑所在局域网需有一台在线的 DirectDesk 桌面端作为助手。将发起电脑与助手配对。在发起电脑的「安全与访问」中复制本机设备公钥。在助手的「我的设备」中，找到发起电脑，进入「设备设置」，核对公钥并登记目标 MAC，点「允许此设备请求代发」。之后从发起电脑选择助手，点「通过此助手唤醒」。助手可随时「撤销代发」。

「已发送唤醒包」表示已发出广播。等目标电脑和远控服务上线再输入 ID 连接。每个助手为每台发起设备登记一个固定目标。唤醒和登录分别授权，免密控制可以保持关闭。

### Android 测试版

ARM64 测试包使用独立应用标识 `org.directdesk.client`。核对摘要并安装后，在连接页输入、粘贴或选择最近连接的设备 ID，按提示输入访问密码或等待被控端确认。手机和电脑需使用同一 ID 服务。当前 Android 版本的验收范围为主控端 ID 连接、桌面画面和触控。私网配对和跨网开机助手使用桌面版。测试签名 APK 供预发布体验，切换到不同签名时需先卸载同应用标识的测试包。

若电脑使用 Guest 安装包或已启用自建 ID 服务，在电脑端打开 **代理与加速 → 手机扫码配置**。在手机连接页点右上角扫码，可用相机或从相册选择图片。核对并确认后输入电脑 ID。二维码只包含当前 ID 服务器、首个中继和签名公钥，显示 60 秒。切换服务后先重启电脑端再扫码。登录仍需电脑端确认或密码。

连接后点右下角触控板。单指移动，轻触单击，双指滚动，按住左键配合另一指拖动。快捷键栏支持 Esc、Tab、方向键和翻页键，滑动可找到复制、粘贴、全选、撤销和保存。连接 Mac 时自动使用 Cmd 组合键。收起或切到后台时自动松开按键。

### 校园网直连

两台设备位于同一校园网、分别接入不同路由器时，在两端新版桌面客户端打开「代理与加速 → 校园网 UPnP 映射」。路由器需要支持 UPnP IGD 且允许限时租约。每端从 41112–41127 选择一个空闲端口，映射 EasyTier 的 TCP 和 UDP 加密入口。旧 EasyTier 可继续使用 11010。两端通过已连通的私网交换经过认证的映射地址。设备卡显示「P2P 直连」时，远控流量走设备间链路。路由器显示「已映射」仅表示已取得本端租约。

自建模式可以先通过中继交换信息，再自动切到直连。社区仅直连模式需要先有可用的数据路径才能交换校内地址。Linux x64 开启「绑定出站网卡」后，IPv4 UDP 的 STUN 与打洞会优先使用活动物理出口。校园网隔离或出口防火墙可能阻止直连。

## English

This branch uses a Rust desktop client built with eframe and egui on Windows, Linux and macOS. It links the remote session engine directly and presents the latest decoded frame with OpenGL. Android and iOS retain the Flutter client. See the [build guide](docs/releasing.md).

DirectDesk combines the native RustDesk desktop session with a paired DirectLink private network. Connect by device ID or select a paired device to open a private session in the same window. Each desktop installer contains the application and both EasyTier processes. [Releases](https://github.com/John962-65/DirectDesk/releases)

**Install.** Compare the downloaded file's SHA-256 with its entry in the same release's `SHA256SUMS.txt`.

- **Windows x64** — choose the MSI or its offline EXE installer. The bundled Windows Sidecar uses Zero-TUN. RustDesk, Npcap and WinPcap require no separate installation.
- **macOS** — choose the Apple Silicon or Intel DMG and drag DirectDesk into Applications. These builds are ad-hoc signed and have no Developer ID notarization. If quarantine blocks the verified app, run `xattr -cr /Applications/DirectDesk.app`. Grant Screen Recording and Accessibility access when prompted.
- **Linux x64** — install the DEB with `sudo apt install ./DirectDesk-<version>-linux-x64.deb`, or mark the AppImage executable and launch it on a compatible GTK 3 desktop. The AppImage uses the host's desktop libraries, including X11, PulseAudio and GStreamer. The build baseline is Ubuntu 22.04.
- **Headless Linux** — extract the headless archive and run the two commands above from its top-level directory. The dry run previews its dedicated systemd tunnel unit. Joining takes an owner-only invite file. Omitting the invite creates a private network. The bundled `bin/directlinkd --help` lists CLI operations. Use the desktop package for graphical sessions.

**Running alongside RustDesk.** Each application has its own service, password and settings. Standalone RustDesk can keep TCP 21118 and UDP 21119. DirectDesk uses loopback port 21128 by default when incoming control is enabled, and DirectLink uses UDP 41109 for LAN discovery. Upgrade both ends together when moving from a build that used 21118. DirectDesk migrates the default port on startup and retains pairing, the control setting and stable local forwards. Keep custom ports consistent on both ends.

**Recovery.** Updated Linux x64 peers in self-hosted mode can switch an active UDP session to an already connected gateway after three missed probes. Two successful probes let the original link resume. The isolated test allows two seconds to decode a fresh frame. Internet performance depends on both routes, loss and relay load.

**Display.** Toggle fullscreen with **F11** or **全屏**. Move the pointer to the top center to reveal the toolbar. In **显示**, choose fit, actual pixels, 125% or 150% for local viewing. Drag the scrollbars to pan. The wheel controls the remote app. With control permission, choose an advertised resolution to change the remote screen. **初始** marks the original mode. The remote desktop attempts to restore it when the last viewer disconnects.

**Video.** In **画质**, choose smooth, balanced or high quality independently of automatic, 15, 30, 60, 90 or 120 FPS. On a direct path, automatic mode can request 120 FPS through 2560×1440 with accelerated low-latency presentation, or 60 FPS at higher resolutions. Automatic mode limits relayed sessions to 30 FPS and re-evaluates on a live upgrade. Manual targets persist per peer. Public relays also cap manual targets at 30 FPS. On a high-refresh display, try 90 FPS and compare decoded and submitted frames during sustained motion before selecting 120 FPS. Check actual decoded and submitted frames, queue, decode and render wait times in the same menu. Static screens use on-demand frames.

When decoding falls behind, the viewer requests a temporary frame rate limit and shows it in the quality menu. The limit rises as the queue drains. Your saved target stays in place. With H.264 or H.265 hardware decoding, the viewer can keep a reference frame on the GPU when a newer picture is waiting. Recording keeps the full sequence. Decoded FPS includes these reference frames. Submitted FPS counts new pictures passed to the renderer.

Congestion, public relay policy, capture rate, codecs and display speed affect the delivered rate. Supported hardware paths upload NV12 directly with RGBA fallback.

**Low-latency display.** On the controlling computer, enable **代理与加速 → 低延迟显示** to try reducing the time between input and visible feedback. The default follows the active graphics driver. You can override it or restore automatic selection. Exit and reopen the main window after changing it. When enabled, the main window requests presentation without vertical sync. The driver or compositor may override that request. If you notice tearing or higher power use, clear the checkbox and reopen the main window.

**Color and games.** Enable **画质 → 真彩 4:4:4** for fine color detail. Check the negotiated sampling mode before comparing results. Windows hosts can compress HDR highlights for SDR viewers. In **手柄**, select keyboard mapping or native forwarding for a secure, authorized desktop. Controllers use XInput on Windows and SDL2 on Linux and macOS. Native targets require an existing ViGEmBus on Windows or writable uinput on Linux. With updated peers, keyboard mappings support held buttons and stick directions. Switching tabs, losing focus, unplugging the controller or revoking permission releases the controls. After a disconnect the host releases keys 700 ms after the last update.

**Virtual displays.** Windows hosts with an available IDD expose virtual monitor controls under **显示**. A headless Linux desktop with Xvfb, xauth, xrandr, D-Bus and a session manager can run `directdesk --check-virtual-display 1920x1080@120`, then `directdesk --virtual-display 1920x1080@120` from an idle account. Sign out of that desktop to stop it.

**Relay pool.** Separate up to six custom relay endpoints with commas. Direct connections start independently. When a relay is needed, DirectDesk races TCP connections and caches the first successful endpoint for 15 seconds. If the host has already joined a listed relay, the controller tries that node first. If the connection fails or stalls, the controller tests the other nodes and asks the ID service to reconnect both peers on the chosen relay. Configured proxies and WebSocket sessions use the configured order.

**Wake-on-LAN.** Keep power connected and enable wake in the target firmware and wired adapter. On the same LAN, open **我的设备 → 远程开机** and enter the target MAC address. For remote wake, pair the requesting computer with an always-on desktop helper on the target LAN. On the helper, select the requester and choose **设备设置**. Verify the device public key shown in **安全与访问**, register one fixed target MAC and select **允许此设备请求代发**. On the requester, select **通过此助手唤醒** next to the helper. The helper can revoke this grant independently of desktop login. Delivery confirms the local broadcast. Wait for the target to come online before connecting.

**Android touchpad.** Open the lower-right touchpad in an active session. Move with one finger, scroll with two, hold the left button to drag and use the shortcut bar for navigation.

**Phone setup.** On a desktop with an active Guest or self-hosted ID service, open **代理与加速 → 手机扫码配置**. Tap the scan button on the phone's connection page and use the camera or select an image. Check the details and confirm. The QR code shows the current ID server, first relay and verification key for 60 seconds. Restart the desktop after changing servers before sharing a new code. Host approval or a password is still required.

**Android preview.** Install the verified ARM64 test APK and enter, paste or select a recent computer ID. Complete the host's normal approval or password challenge. Both devices must use the same ID server. This preview covers outgoing ID sessions, video and touch input. Pairing and wake helpers use the desktop application. An APK signed by another key requires removing the test build with the same application ID first.

**Optional ID mapping.** Upgrade both desktops. On a router you manage, enable LAN discovery and **代理与加速 → ID 直连 → 允许 ID 会话临时映射 UDP 端口（UPnP / PCP / NAT-PMP）**. This local setting defaults to off. After login, a pending trial can request one temporary UDP mapping on the default gateway. Either peer can provide a reachable endpoint, including the home router when the other peer uses a mobile hotspot. DirectDesk uses UPnP IGD for a public IPv4 gateway or tries PCP on the same gateway when IGD has no public address. A silent PCP gateway gets one retry on the same socket. A gateway that explicitly reports an unsupported PCP version can instead grant a short NAT-PMP lease. A carrier NAT requires an upstream mapping service for PCP to work through it. DirectDesk renews a lease only for a live ICE socket and requests deletion on disconnect or opt-out. The relay stays available when both NATs randomize ports and no viable mapping or IPv6 path exists.

**Campus connections.** In the desktop application, enable campus UPnP on both upgraded devices behind separate routers. Each IGD must allow temporary mappings. DirectDesk chooses one available TCP and UDP port in 41112–41127 for EasyTier. It exchanges signed endpoint information over the existing overlay. A self-hosted relay can bootstrap this exchange. Community P2P-only mode requires an existing direct path. Check the selected path on the peer card. A local lease alone cannot guarantee peer reachability. On Linux x64 the outbound device setting also applies to IPv4 UDP STUN and hole punching.

**Connect by ID.** Copy the host ID on **远程控制** (Remote control). Enter or paste it in the same view on the controller and press Enter. Both computers must use the same RustDesk ID service. The host can approve the request or require a password. Pairing is optional. Select **显示** to reveal the one-time password for 15 seconds. Open **安全与访问 → ID 访问** to manage approval and password settings.

Sessions open as tabs in the same window. Select **最近连接** (Recent connections) to reconnect, checking the device ID. The menu beside **连接** (Connect) offers file transfer, camera, terminal, TCP tunneling and approval requests.

When both updated devices share a private network and the host allows incoming control, DirectDesk can switch to a direct LAN or P2P route before login. It checks the same ID and signing key on both connections. Previously pinned controllers may then use trusted access. Entering the same ID or selecting its matched card returns to the open session.

**Custom directory and relay.** On both computers open **代理与加速 → ID 服务器与中继 → 自定义 ID 与中继**. Enter the same RustDesk-compatible hbbs and hbbr endpoints and the signing public key from id_ed25519.pub. Use a hostname or IP with a port, for example `id.example.org:21116` and `relay.example.org:21117`. Enclose IPv6 literals in brackets. Leaving the relay empty lets the host default to the next port and the viewer follow the advertised relay. Keep the ID server and public key to change just the relay. Restart the background service and app on both devices or reboot, then recheck the ID. Direct connections still take priority. Choose **恢复默认配置** and restart to revert.

**Guest connections.** When native UDP and TCP attempts run together, an encrypted relay that finishes first allows up to 400 ms for the other attempt to establish a direct connection to the same verified host. If it fails or takes longer, login proceeds on the ready relay. Forced relay takes precedence.

After a relayed first frame, compatible desktops with WebRTC enabled can retry direct UDP inside the authorized ID session. This works for unpaired guests, including those using **更多方式 → 请求对方确认** (Request approval). The host must approve that request before a guest trial can begin. The existing relay carries video and input during the trial. A verified switch changes the badge to **Direct**. Restricted NAT, blocked UDP or poor trial quality can keep the session on the relay.

**If the direct path stalls.** When both peers support recovery, a guest desktop switching from an encrypted TCP relay to WebRTC keeps the original relay on standby. Video and input travel directly. If the direct path stalls or the relay wins three consecutive latency comparisons by a clear margin, the same tab resumes on the relay, replays unacknowledged actions and retries direct connectivity. Losing only the standby leaves the direct desktop usable. Losing both paths requires reconnection.

**On lossy networks.** The receiver briefly allows for reordering before requesting a missing packet. After recent loss, the sender can add parity to dense bursts so the receiver can reconstruct a missing packet locally.

Compatible peers exchange ICE candidates as they appear. Updated peers use up to three round trips on the authenticated desktop stream to coordinate the first UDP checks for public IPv4 mappings. Each peer uses its own monotonic clock.

The controller interleaves IPv4 and IPv6 checks and compares measured round trips before nomination. IPv6 wins within a 5 ms RTT bucket. The host list reserves early slots for the preferred IPv4 source and up to three distinct global IPv6 /64 prefixes. The second pass distributes checks across observed alternate public exits. Both ends retry lost STUN requests on the original socket and can sample four local UDP port ranges during a pending attempt. Each supplemental socket can try up to four locally configured STUN destinations, even if all initial probes time out. A second pass on each block uses a fresh socket and prefers a STUN server that observed a different public address, then one with a different server IP. When a STUN server sees a translated source port, each peer can also advertise one existing high local port at that same public address. This helps when the peer route preserves the port and the STUN route rewrites it. If a path passes connectivity checks but fails the transport handshake, the controller can retry IPv4 mappings or IPv6 separately. Older peers can still exchange complete descriptions. **Show quality monitor** distinguishes missing mappings on each side, unreachable peers, and handshake or identity failures. When the first direct path is too slow, the monitor reports its measured round trip. A separate retry uses just the IPv4 STUN mappings so a slow adapter cannot keep winning nomination. Subsequent attempts restore all candidates.

With three distinct responding STUN addresses, DirectDesk checks port allocation on one socket. Two equal steps on the same public address allow a prediction that can tolerate one skipped allocation or a neighboring port. When only two STUN addresses respond, DirectDesk repeats the observation on a second socket and checks for consistent egress and allocation behavior.

If one side has a stable mapping and the other side has a variable mapping, two upgraded peers can negotiate short-lived UDP candidates within an authorized ID session. Ordinary direct paths get the first opportunity. Selection or trial expiry releases unused sockets. If both mappings vary, each end classifies the observed ports as clustered, split, widely dispersed or unknown. Both try to reuse one advertised public mapping apiece.

With TCP punching and WebRTC enabled on both desktops, the peers coordinate outbound TCP connections. A global IPv6 pair can work even when UDP is blocked. IPv4 first tries the original source port. If a router rewrites the TCP port and reuses its mapping across destinations, updated desktops can retry using the high ports observed by their configured ID servers. Self-hosted servers need to accept connections on the TCP NAT test port, normally one below the ID port.

Both TCP and UDP must pass identity, latency and fresh-frame checks. If both networks assign independent random ports per destination, enforce strict return filtering and offer no reachable IPv6 or router mapping, expect to use a relay.

With both desktops updated, **代理与加速 → ID 直连 → 局域网和上级私网直连** is enabled by default. When the routers share an upstream private network, the application queries their WAN addresses through UPnP and tries the existing UDP sockets over that network. Both sides must allow LAN discovery. If public STUN is unavailable, the gateway-facing host socket may still work. Either participant can disable this option. [Privacy and authentication](SECURITY.md)

On Windows and Linux, the local **代理与加速 → ID 直连** uplink option is off by default. With that option and router discovery enabled, the authenticated peer can also try the public address reported by the local gateway over UPnP or NAT-PMP. This read-only fallback reuses a previously advertised port. When external UDP and STUN fail, a high host port can also support a simultaneous TCP open. The gateway must preserve the source port for that transport. Enabling it can route IPv4 STUN and subsequent direct traffic outside a system TUN. Windows requires a single eligible Ethernet or Wi-Fi gateway. Linux uses a live default gateway and also honors the original paired profile with proxy coordination and outbound binding enabled. Explicit application proxies and forced relay take precedence. Proxy coordination can add the local ID server, configured relay and default STUN addresses to the TUN exclusion list.

If the toolbar shows **此设备已设置强制中继**, select **恢复自动选路** (Restore automatic routing) on the controller. This clears the saved relay preference for this device in the current ID directory. Video and input continue over the authenticated session while DirectDesk tests a direct path. Future connections from Home or Recents use automatic routing. Application proxy, WebSocket and session restrictions still apply.

DirectDesk tries the private path for up to three seconds before login. If the first frame arrives over an ID relay, two compatible peers can still switch to an available paired LAN or P2P path in the same tab. The controller verifies the host again. The host measures three round trips and sends a copy of a fresh keyframe over the candidate path. The relay carries input and video throughout the trial. It closes on a successful switch, preserving the existing login. A slow trial or missing frame keeps the relay active and schedules a retry. The session toolbar shows trial status and timing alongside live connection metrics.

Cancelling login or closing the last session releases the temporary forward while preserving the port preference for next time. The tab reports the active path. A failed private check, an unavailable forward, a legacy host or a force-relay setting keeps the native ID session and its normal authentication. Native ID connections may use a relay. Use the paired device card to connect independently of the ID service or to restrict a request to the overlay.

**Independent LAN keyboard and mouse sharing.** Enable **鼠标跨屏** (LAN mouse) on both computers on the same local IPv4 subnet. Wired and wireless links can mix. On the computer with the mouse, select the other computer and its physical direction. Compare the ten digits on both displays and confirm on both within 60 seconds. Keep **登录桌面后自动连接** (Connect at login) enabled on both for a minimized launch and automatic reconnect after desktop login. Discovery lasts two minutes and can be restarted. Allow local UDP broadcasts and TCP on port 45471 on the trusted LAN. No ID server, private network membership or video session is required. Either user can pause or remove the pair. Only one controller and one receiving desktop are active. OS input permissions may require another prompt.

**Follow the pointer with your keyboard.** On both computers, enable **键盘跟随鼠标** and approve **允许键盘控制** locally. Once both say **键鼠已联动**, move across the seam and click a text field. Physical keys and shortcuts follow the pointer and use the receiving computer's layout and input method. Move back or press **Esc** to return. This permission defaults to off and is remembered only for the approved pair. Disabling it on either computer ends keyboard control. Older peers can still share the mouse.

With both desktops upgraded, enable **共享剪贴板** (Share clipboard) and confirm locally on each computer. Only new copies sync. After **剪贴板已共享** appears, copy text (up to 1 MiB) or a screenshot (up to 8192 pixels per side and 64 MiB of RGBA data) on either desktop and paste on the other. For regular files, confirm the list at the source, choose **接收到剪贴板** on the destination and paste in a file manager before copying again, disconnecting or disabling sharing. Clipboard sharing defaults to off. Both choices persist for this pair. Copied passwords may travel too. Either user can turn sharing off.

Drag files to the chosen edge on the controlling desktop and release over the drop target. Either computer can also choose **选择文件** (Choose files). Confirm the list on the sender and choose a destination on the receiver using its own input devices. Each transfer accepts up to 128 regular files. Choose another directory if a file already exists. On Wayland, use the file picker.

**Mouse sharing in a remote session.** Authenticate by ID or a private device card. Choose **鼠标跨屏** (Mouse sharing) in the remote toolbar, select where the remote display sits and enable sharing. Pause at that physical edge for 180 ms. Move back across the seam to return. The corners have a 24 px dead zone. One remote display is active per session. The file tab of the same desktop keeps the drop target active. Returning home, changing devices, disconnecting or losing control permission ends sharing. If the remote desktop goes silent for about three seconds, the pointer returns locally. Enable sharing again after reconnection.

**Platform controls.** Windows, macOS and Linux X11 support **Esc** to return and **Shift** at the edge to open the file window. Grant Accessibility permission on macOS. On Wayland, allow pointer capture through a desktop with InputCapture and EIS. Move back through the seam or let the pointer rest for 30 seconds. The file window also works without the portal.

**Shared clipboard.** In the remote toolbar, **剪贴板 → 双向同步文字和图片** synchronizes new text and screenshots in the selected desktop tab. Paste with Ctrl+V or ⌘V. Use **发送本机文字或图片** for a selection made before connection. After disabling sync, Paste uses the remote computer’s clipboard.

**Two-way file clipboard.** Update both desktops. In an encrypted remote session select **剪贴板 → 双向文件剪贴板** and wait for the connected indicator. Copy files locally and paste in a focused remote folder, or copy inside the remote view and paste locally after the confirmation. Use Ctrl+C / Ctrl+V (⌘C / ⌘V on macOS). For a slow transfer use the target folder’s Paste menu after delivery. Each selection supports up to 128 regular files totaling 256 MiB. Complete the paste before changing tabs, disabling sharing or disconnecting. The feature needs keyboard, file and clipboard permissions.

**Move files between computers.** On Windows, macOS and Linux X11, drag files to the selected edge and pause for half a second. Release them over the DirectDesk drop target. This also works with the remote window minimized. On all desktops, you can drop files directly onto the remote view with sharing enabled. Choose a destination in the authenticated file window, select **发送拖入的文件** (Send dropped files), review the device, folder and file list, then confirm. After switching devices, reconnecting or restarting sharing, drop the files again. The list is kept in local memory for one use by the matching peer and expires in 90 seconds. You can also select **传输文件** (Transfer files), drop files into the remote folder or copy them locally and select **粘贴文件** (Paste files). Send up to 128 regular files per operation. Use the download action for the reverse direction.

**Pair and connect.** On the first device, open **配对与网络** (Pairing and network) and create a network. Choose **LAN only** for server-free discovery. **Community signaling** uses a shared seed to help establish an encrypted peer-to-peer path (`private_mode=true`, `p2p_only=true`). **Self-hosted relay** uses a seed with the same network identity and permits relay fallback (`private_mode=true`, `p2p_only=false`). Deliver the invite privately and paste it on the second device. Enable incoming DirectLink control under **安全与访问** (Security and access) on the destination, then select its card on the controller. Home shows up to four paired devices with reachable peers first. Open **我的设备** (My devices) for the full list, SSH and wake requests. Use **设备设置** (Device settings) to save an SSH username or verify a device public key. Native password or local approval is the default. Use **安全与访问** to revoke access or force-disconnect existing private sessions. Leave the network under **配对与网络**. Diagnostics exports a redacted Markdown or JSON report.

The device card and session toolbar display the selected EasyTier carrier on direct paths. Relayed latency is a routing estimate. A dash indicates unavailable measurements, including end-to-end relay loss. The monitor also shows FPS, target bitrate and the codec negotiated by both endpoints.

**Waiting for direct connection** means discovery succeeded and the current policy requires a direct route. Desktop and SSH become available once that route forms. To allow fallback through your own relay, edit the local signaling mode under **Proxy and acceleration** on each device. Applying the change restarts the local tunnel and disconnects active sessions. Pairing and trust settings are retained. Copy a fresh invite for new devices.

## Source and releases

The **项目源码** link in the sidebar opens the release build's Git revision. Clone that revision recursively to obtain the RustDesk and DirectLink sources and apply the checked-in overlays. Rust 1.89.0 and the Cargo lockfile are shared across the desktop targets. Cargo builds the desktop client. The mobile workflow generates FRB with Flutter 3.22.3 and builds with Flutter 3.24.5. [Build and release steps](docs/releasing.md) · [Integration decisions](docs/ADR-003-directdesk-m2-embedded-runtime.md) · [Project plan](docs/directdesk_route1_plan.md) · [AGPL-3.0](LICENSE)
