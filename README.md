# Mi Clip for Linux

> Linux 移植：基于 [mnhkahn/mi-clip](https://github.com/mnhkahn/mi-clip)，保留上游版权与出处。
> 上游作者已明确同意自由修改、发布和使用；本仓库以 MIT 许可证发布，详见 [LICENSE](LICENSE)
> 与 [NOTICE](NOTICE)。这是非官方移植，与小米及上游作者无隶属或背书关系。
>
> **macOS 用户请使用上游 [mnhkahn/mi-clip](https://github.com/mnhkahn/mi-clip)；本仓库专注 Linux。**
> 上游 macOS 文档保留在 [README-UPSTREAM.md](README-UPSTREAM.md)。

在 Ubuntu / Linux 上复用 [mi-clip](https://github.com/mnhkahn/mi-clip) 已验证的协议实现，提供：

- 小米互联共享剪贴板：本机复制 UTF-8 短文本 → 手机粘贴；手机复制 → 本机剪贴板。
- 本机剪贴板历史：文本与图片，最多 500 条 / 512 MiB。
- 手机系统分享的文件保存到 `~/Downloads`（复用项目的 file-sharing 实现）。
- 手机端只用系统内置「互联」，不安装新软件；本机不加载小米官方库。

协议细节见作者的博客：[mi-clip 协议](https://blog.cyeam.com/rust/2026/10/18/mi-clip-protocol)。

## 与 macOS 版的差异

- 没有 macOS 那样的菜单栏面板；常驻服务会注册 **系统托盘图标**（StatusNotifierItem /
  AppIndicator），左键点击打开历史列表，右键菜单提供历史、状态、暂停记录、清空和退出。
- 剪贴板后端使用 [arboard](https://crates.io/crates/arboard)（Wayland / X11）。
- 设备发现使用纯 Rust 的 [mdns-sd](https://crates.io/crates/mdns-sd)，不依赖 Avahi 守护进程。
- HTTPS 使用 rustls（ureq），不依赖 libcurl。

## 快速安装（推荐）

从 [Releases](https://github.com/LI8QIAO/mi-clip-linux/releases/latest) 下载
`miclip-linux-x86_64.tar.gz`：

```bash
tar xzf miclip-linux-x86_64.tar.gz
install -m755 miclip ~/.local/bin/
miclip login
miclip install-service
systemctl --user daemon-reload
systemctl --user enable --now mi-clip.service
miclip install-desktop   # 可选：把 Super+V 绑定到 miclip pick
```

要求：x86_64 Linux + glibc 2.34+（Ubuntu 22.04 / 24.04），图形会话，手机与电脑同一局域网。

## 环境要求

- 运行：x86_64 Linux、glibc 2.34+、图形会话（Wayland 或 X11）。
- 可选：`zenity`（历史弹窗）、`libnotify-bin`（复制提示）、`systemd` 用户服务。
- 从源码构建：Rust 1.95 或更高（`rustup` 安装最新 stable）。

## 构建

```bash
cargo build --release --no-default-features --features linux --bin miclip
sudo install -m755 target/release/miclip /usr/local/bin/miclip
```

只编译 Linux 客户端，不需要 Xcode/Swift/Node/Python。

## 首次登录

```bash
miclip login
```

- 终端会显示二维码并保存 `~/.local/share/mi-clip/qr.png`。
- 用手机「小米互联」或系统扫一扫扫码，并在手机上确认。
- 二维码约 5 分钟过期；过期后重新执行。
- 成功后写入 `config.json`、`session.json`、`account.pem`、`device/device-cert.pem`，权限均为 0600。

## 运行

前台运行：

```bash
miclip
```

日志会打印设备发现、连接、收发方向（只打印字节数，不打印正文）。

安装为 systemd 用户服务：

```bash
miclip install-service
systemctl --user daemon-reload
systemctl --user enable --now mi-clip.service
# 若服务读不到剪贴板，导入图形会话环境后再重启：
systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP
systemctl --user restart mi-clip.service
journalctl --user -u mi-clip.service -f
```

## 图形界面

- 托盘图标：`Mi Clip`（暂停时变为暂停图标）。左键 → 剪贴板历史弹窗（zenity）。
- 右键菜单：
  - 剪贴板历史
  - 状态（配置、连接、剪贴板、历史数量、设备发现）
  - 暂停记录历史（勾选后不写入历史，同步仍继续）
  - 清空历史…（二次确认）
  - 退出（停止服务，systemd 不会自动重启）
- Ubuntu 默认带 AppIndicator 支持；如果看不到图标，检查「扩展」里是否启用了
  Ubuntu AppIndicators，或执行：
  ```bash
  systemctl --user restart mi-clip.service
  ```
- 暂停状态保存在 `~/.local/share/mi-clip/history-paused`，删除该文件即恢复记录。

## 剪贴板历史

```bash
miclip history                 # 最近 25 条
miclip history -n 100
miclip history --search 关键词
miclip copy 42                 # 写回系统剪贴板
miclip pick                    # zenity 弹窗选择（无图形环境时退回终端）
miclip delete 42
miclip clear --yes
miclip put-image 图片.png      # 写入图片剪贴板并保持，便于测试手机粘贴
```

历史保存在 `~/.local/share/mi-clip/history.jsonl`，图片在 `~/.local/share/mi-clip/blobs/`。
文本最多 8 MiB / 条，图片最多 32 MiB / 张；超出协议 3072 字节的文本只会进本机历史，不会同步到手机。

绑定快捷键：

```bash
miclip install-desktop
```

然后在「设置 → 键盘 → 自定义快捷键」新增命令 `miclip pick`（推荐 `Super+V`）。
GNOME Wayland 下也可以直接把该快捷键指向 `miclip pick`。

## 常用命令

```bash
miclip status        # 配置、常驻进程、剪贴板、历史、设备发现状态
miclip discover      # 一次性扫描 8 秒
miclip enable        # 开启局域网发现
miclip disable       # 关闭局域网发现（已有连接不断）
miclip --help
```

## 协议支持范围

- 双向 UTF-8 短文本，单次最多 3072 字节；不支持富文本或长文本同步。
- 兼容 HyperOS 以未加密 mode-0 本地消息推送手机剪贴板的实现（上游代码只接受加密 mode-1）。
- 手机端需保持亮屏、解锁，并让「小米互联」处于可用状态；手机休眠时连接会超时，唤醒后自动重连。
- 上次成功连接的地址会缓存在 `last-endpoint.txt`，mDNS 暂时消失时仍可直接重连。
- 图片：Linux 复制的图片会生成 PNG 声明给手机，手机兼容应用可直接粘贴；单张 ≤32 MiB。
- 文件：Linux 文件管理器复制的普通文件通过 X11/XWayland 的 `text/uri-list`
  读取，手机粘贴时按需传输；已验证单个文件。若剪贴板文本整段都是已存在的绝对文件路径，
  也会按文件处理，避免把路径当文本发给手机。
- 手机「分享 → Clip」发送的文件会完整校验后保存到 `~/Downloads`；已验证单文件，沿用上游
  128 文件 / 8 GiB 上限。
- 手机复制图片/文件后自动写入 PC 剪贴板仍不支持；图片/文件请用手机分享面板发送。
- 剪贴板历史保存文本与图片，不保存文件列表；文件仍由系统剪贴板提供。
- 同一局域网 + 手机开启互联；协议广播名仍为 `Clip`。

## 故障排查

**`miclip discover` 没有设备**

- 手机和电脑必须在同一局域网，路由器不要开启 AP 隔离。
- 手机解锁并打开「互联」页面。
- 检查防火墙是否放行 UDP 5353（mDNS）。
- 日志里出现 `_lyra-mdns._udp` 解析失败时，确认网络没有禁用组播。

**剪贴板不可用**

- 确认运行在图形会话中（`echo $WAYLAND_DISPLAY $DISPLAY`）。
- GNOME Wayland 的后台剪贴板读取依赖合成器支持；若日志提示 clipboard unavailable：
  - 使用 systemd 服务时先 `import-environment`；
  - 或在登录界面选择「Ubuntu on Xorg」；
  - 或把 `zenity`/`wl-clipboard` 环境补齐后重试。

**登录后一直“等待登录配置”**

```bash
miclip status
```

确认 `~/.local/share/mi-clip/config.json`、`session.json`、`account.pem`、`device/device-cert.pem` 都存在。
小米账号接口或证书策略变化时，需要重新 `miclip login`。

## 安全说明

- 不接触小米账号密码：扫码登录只换取 `miconnect` 服务会话；会话、`ssecurity`、设备私钥和证书
  都只在本机，目录 0700、文件 0600。二维码授权只能使用一次，登录成功后程序会删除二维码与状态文件。
- 只向小米账号/证书接口发请求（`account.xiaomi.com`、`sts-idm.api.io.mi.com`、
  `idm.api.io.mi.com`），并校验 HTTPS、主域名和 STS 路径。Linux 使用 rustls + 内置 Mozilla
  根证书（webpki-roots），不读取系统自定义 CA。没有接入任何分析或第三方上报；Linux 构建不包含
  PostHog 统计。
- **手机 → PC 的剪贴板文本是 HyperOS 以未加密 mode-0 发送的**，同一局域网的可抓包者能看到内容，
  同网段的中间人也能伪造该方向的剪贴板内容。PC → 手机文本和所有文件/图片通道使用会话密钥加密。
  在不可信网络下可在服务中设置 `Environment=MICLIP_ALLOW_PLAINTEXT=0` 关闭该方向：
  `systemctl --user edit mi-clip.service` 后加入，再重启服务。
- 剪贴板历史是**本机明文**保存的：密码管理器复制的内容若带有
  `x-kde-passwordManagerHint` 会被跳过，但普通应用里的敏感文本仍会入库。可用
  `miclip delete ID` / `miclip clear --yes` 清理。
- `miclip` 的调试开关 `MICLIP_DEBUG=1` 会打印消息类型和长度；只有同时设置
  `MICLIP_DEBUG_RAW=1` 才会输出原始报文字节（其中可能含手机发来的明文剪贴板内容）。
  不要把调试日志长期留在 journal 或共享出去。
- 设备私钥、会话令牌和历史无法防御本机 root、恶意软件或物理接触已解锁账户的攻击。
- 手机休眠时连接会断开重试；这不影响账号安全，但唤醒前无法同步。

## 许可证与署名

- 本项目以 **MIT License** 发布，见 [LICENSE](LICENSE)。
- 上游：`mnhkahn/mi-clip`，Copyright (c) 2026 mnhkahn。
- Linux 移植与修改：`LI8QIAO/mi-clip-linux`，Copyright (c) 2026 LI8QIAO。
- 上游作者已同意自由修改、发布、使用；授权说明见 [NOTICE](NOTICE)。
- 第三方 Rust 依赖使用各自许可证，列表见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。
