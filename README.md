# meow-tui

一个用 [ratatui](https://ratatui.rs/) 编写的 **meow-rs 终端客户端**。meow-rs 不是作为外部进程启动，而是通过
`meow-config` / `meow-tunnel` / `meow-listener` / `meow-dns` / `meow-api` 这些库**直接嵌入当前进程**，TUI 通过
同进程内的 REST 控制面（loopback HTTP）管理内核。

```
┌ meow-tui ─────────────────────────────────────────────────────────────┐
│ ● 运行中   http://127.0.0.1:9090   [rule]  混合 :7890                 │
│  1 概览 · 2 订阅 · 3 代理组 · 4 规则 · 5 资源 · 6 连接 · 7 内核      │
│  8 DNS · 9 嗅探 · 0 日志                                              │
└───────────────────────────────────────────────────────────────────────┘
```

## 功能

| 页面 | 能力 |
| --- | --- |
| 概览 | 内核状态、当前节点、运行模式、端口、监听器、实时上下行速度与最近 90 个采样的流量图、连接数、内存、最近日志 |
| 订阅 | 查看/新增/删除订阅，单个或全部刷新，关键字过滤，按订阅控制代理连接 TLS 与证书校验，显示每个订阅贡献的节点/组/规则数量 |
| 代理组 | 单页「代理组与节点」树形视图，组展开后成员按窗口宽度自动多列排列并可直接选择，新增/编辑/删除组，按组/当前节点测速，按延迟排序成员，组名过滤，显示当前节点延迟 |
| 规则 | 查看规则与命中次数，新增/编辑/删除/排序，启用或禁用规则，按类型/内容/目标过滤（规则覆写） |
| 资源 | 默认显示 GeoData：Country.mmdb / GeoLite2-ASN.mmdb / geosite.dat 的状态、大小、更新时间，可编辑 URL / 自动更新 / 间隔并立即更新；←→ 可切到代理提供者、规则提供者列表与手动刷新 |
| 连接 | 实时连接列表、上下行速度、代理链、匹配规则、关键字过滤、按下载/上传/时间/目标排序、关闭单条/全部连接、连接详情 |
| 内核 | 模式、日志级别、混合/HTTP/SOCKS/Redir/TProxy 端口、allow-lan、bind-address、外部控制地址、IPv6、并发拨号、统一延迟、routing-mark、出站网卡、全局 UA、进程查找模式 |
| DNS | 启用/监听地址、增强模式、nameserver/fallback/default-nameserver/节点域名上游、Fake-IP 网段与过滤、hosts 策略、清空 DNS 缓存/Fake-IP |
| 嗅探 | 启用、超时、仅纯 IP、覆盖目标、TLS/HTTP 端口、force-domain/skip-domain |
| 日志 | 内嵌内核日志，带时间戳，支持滚动、暂停/恢复跟随、级别过滤、关键字过滤与清空；连接后台内核时会回放最近日志并实时跟随 |

## 终端主题

界面不写死 RGB 颜色，只使用 ratatui 的 `Color::Reset` 与 ANSI 标准色：背景和正文交给终端默认色，强调色使用 Cyan / Yellow / Green / Red，边框和次要文字使用 DarkGray，选中行使用 `REVERSED` 反显。因此终端切换明暗主题或修改 ANSI 配色后，TUI 会自动跟随，无需额外配置。

## GeoData / GeoIP / GeoSite

meow-rs 使用以下数据库，默认放在 `%APPDATA%\meow-tui`（或 `--dir` 指定的目录）：

| 文件 | 用途 |
| --- | --- |
| `Country.mmdb` | `GEOIP` / `SRC-GEOIP` 规则、DNS fallback-filter |
| `GeoLite2-ASN.mmdb` | `IP-ASN` 规则 |
| `geosite.dat` | `GEOSITE` 规则 |

首次启动会下载缺失文件；默认每 24 小时自动更新。配置示例：

```yaml
geodata:
  auto-update: true
  auto-update-interval: 24
```

更新机制：

- 内核启动后会在后台检查并下载缺失数据库；`meow-tui daemon` 运行时也会持续执行自动更新。
- 打开 **资源** 页，按 `←→` 切到 **GeoData**，可以看到文件状态、大小、更新时间，按 `u` 或 `Enter` 立即更新。
- 按 `e` 编辑 GeoIP/MMDB、GeoSite、ASN 的下载地址，以及自动更新开关和间隔。
- 命令行也可以手动操作：

```bash
meow-tui geo status   # 查看状态
meow-tui geo update   # 立即更新三个数据库
```

- 更新完成后需要重启内核（`R`，或后台模式 `meow-tui stop/start`）才会重新加载数据库。
- 下载是直接 HTTPS；如果 GitHub CDN 不可达，会保留旧文件并记录失败。
- 自动更新计划是内核启动时的快照；修改 `geodata.auto-update*` 后需要重启内核。
- meow-rs 使用 `Country.mmdb`，不读取 mihomo 的 `geoip.dat`，也没有 `db/dat` 数据模式切换；不要混淆。

## 为什么是“库集成”

`src/core/mod.rs` 直接完成 meow-rs 的启动编排：

1. `meow_config::load_raw_config` 读取配置；
2. 在构建前安装进程级选项（routing-mark、interface、UA、并发拨号、keepalive）；
3. `meow_config::build_config` 构建代理、规则、DNS、监听器与 provider；
4. 创建 `meow_tunnel::Tunnel`，发布路由与 health-check；
5. 启动 `meow_dns::DnsServer`、`meow_listener::MixedListener`（HTTP/SOCKS5 混合入站）；
6. 启动 `meow_api::ApiServer`，TUI 通过它完成订阅、代理组、规则、资源、连接等运行时操作。

内核运行在独立的 OS 线程与独立 tokio runtime 中。按 `R` 会先关闭旧内核（释放端口、连接、DNS），再重新加载配置并启动新内核，因此端口修改可以真正生效。

## 构建

需要：

- Rust 1.91+
- CMake 3.22+
- C/C++ 编译器（MSVC / clang / gcc）
- libclang（BoringSSL 的 bindgen）
- **NASM**（BoringSSL 在 Windows/x86_64 上需要）
- Perl（BoringSSL 构建脚本）

Windows（Scoop）：

```powershell
scoop install cmake nasm llvm perl
cargo build --release
```

Linux（Debian/Ubuntu）：

```bash
sudo apt install build-essential cmake perl nasm clang libclang-dev
cargo build --release
```

> meow-rs 的 TLS 后端是 BoringSSL，因此首次构建会花几分钟编译 C/C++ 依赖。

## 运行

```bash
# 默认读取 %APPDATA%\meow-tui\config.yaml；不存在时自动生成一份可直接运行的默认配置
cargo run --release

# 指定配置
cargo run --release -- --config ./config.yaml

# 只校验配置
cargo run --release -- --test

# 启动内嵌内核、打印监听器并探测 REST API 后退出（排查集成问题）
cargo run --release -- --check-kernel
```

默认配置会监听：

- 混合代理 `7890`（HTTP + SOCKS5）
- REST 控制面 `127.0.0.1:9090`（如果端口被占用，会自动退回随机本地端口，标题栏显示实际地址）
- DNS `127.0.0.1:1053`

将浏览器或系统代理指向 `127.0.0.1:7890` 即可。

### 默认配置位置

Windows 下默认保存到：

```text
%APPDATA%\meow-tui\config.yaml
```

即 `C:\Users\<用户名>\AppData\Roaming\meow-tui\config.yaml`。meow-rs 的 geodata、provider 缓存等数据也放在同一目录下。
Linux/macOS 使用系统配置目录（`$XDG_CONFIG_HOME/meow-tui` / `~/Library/Application Support/meow-tui`）。

- `--config <路径>` 可以指定任意配置文件。
- `--dir <目录>` 会把数据和默认配置一起放到指定目录（相对 `--config` 也会基于该目录解析）。
- 目录不存在时会在启动时自动创建。

## 后台内核 / 自启动

除了内嵌模式，meow-tui 也可以把内核作为后台进程常驻。TUI 启动时会自动检测并连接已经运行的后台内核；这样退出 TUI 后代理仍在运行，下次打开 TUI 直接接管。

```bash
# 启动后台内核（已运行则只打印状态）
meow-tui start

# 查看后台状态
meow-tui status

# 停止后台内核
meow-tui stop

# 注册登录自启动 / 用户服务，并立即启动
meow-tui install

# 停止并移除自启动 / 用户服务
meow-tui uninstall

# 前台运行无界面内核（给系统服务管理器使用）
meow-tui daemon
```

平台实现：

- **Windows**：写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 登录自启动项，登录时执行 `meow-tui launch`：拉起分离的守护进程后立即退出，控制台窗口只会闪现一下。不依赖 VBScript / PowerShell / 计划任务，不需要管理员权限，但不是 SCM 系统服务。
- **Linux**：安装 `~/.config/systemd/user/meow-tui.service`，`Restart=on-failure`。
- **macOS**：安装 `~/Library/LaunchAgents/com.meow-tui.daemon.plist`，仅异常退出时重启。

后台状态保存在 `<APPDATA>/meow-tui/daemon.json`，日志在 `<APPDATA>/meow-tui/logs/meow-tui.log.YYYY-MM-DD`。重新打开 TUI 连接后台内核时，会回放最近的日志文件并继续实时跟随新增日志。如果已经有后台内核，TUI 标题栏会显示“后台运行”，此时 `R` 不会重启内核，请使用 `meow-tui stop` / `meow-tui start`，或在 TUI 内核页按 `x`。

### 在 TUI 内操作

打开 **内核** 页，顶部有一块“后台内核”面板：

- `b`：停止当前内嵌内核，启动后台内核并立即接管（之后退出 TUI 代理仍在运行）。
- `x`：停止后台内核，并自动切回内嵌模式（退出 TUI 时内核会停止）。
- `a`：启用 / 移除登录自启动（Linux 为 systemd 用户服务，macOS 为 launchd 用户代理）。

切换过程中面板会显示“处理中”。如果后台内核启动失败，会自动回退到内嵌模式并在提示条显示原因。自启动注册只影响下次登录，不会重复启动当前内核。

> Windows 上如需真正的 SCM 系统服务（开机即启动、LocalSystem），需要管理员权限和额外的服务封装；当前默认提供的是用户级登录自启动 + 后台内核。

## 快捷键

| 按键 | 作用 |
| --- | --- |
| `Tab` / `Shift+Tab` | 切换页面 |
| `1`-`9` / `0` | 直接跳转页面 |
| `↑` `↓` | 选择条目/字段 |
| `r` | 刷新当前页面 |
| `R` | 重启内嵌 meow-rs 内核（后台模式请按内核页 `x` 切回） |
| `b` / `x` / `a` | 内核页：切到后台 / 停止后台 / 登录自启动 |
| `?` | 帮助 |
| `q` / `Ctrl+C` | 退出 |

页面内快捷键会显示在底部状态栏，例如订阅页 `a` 新增、`Enter` 刷新、`u` 全部刷新、`f` 过滤、`t` 打开 TLS/证书设置、`d` 删除；代理组页用 `↑↓` 在组和节点间移动，`Enter` 展开/折叠组或直接切换节点，`←→` 折叠/展开，`t` 测速整组、`T` 测速选中节点/当前节点、`s` 成员按延迟排序、`f` 过滤，节点会按窗口宽度自动排成 1–6 列；规则页 `f` 过滤、`o` 编辑 YAML 覆写、`O` 规则文件；连接页 `f` 过滤、`s` 切换排序、`d` 关闭、`D` 全部关闭；日志页 `p` 暂停/恢复跟随、`f` 文本过滤、`l` 级别过滤、`c` 清除过滤、`C` 清空日志。

内核、DNS、嗅探设置页底部会滚动显示当前选中项的完整说明；窗口较矮时只保留这一行。

代理组类型：

- `select`：手动选择节点。
- `url-test`：自动选择延迟最低的节点。
- `fallback`：按列表顺序使用第一个可用节点，不能手动固定。
- `load-balance` / `relay`：自动调度或链式转发，也不能手动指定。

需要手动选择时，按 `e` 把组类型改成 `select`。旧默认配置里的 `Proxy`（只有 `DIRECT`）组会在存在其他组时自动隐藏；新配置不再创建这个组。

### 节点测速

代理组页按 `t` 会对选中组的全部成员调用内核的 `/group/{name}/delay`，按 `T` 对当前节点调用 `/proxies/{name}/delay`。测速 URL 优先使用组自身的 `url:`，没有则使用 `http://www.gstatic.com/generate_204`，超时 5 秒。

结果直接显示在成员列表右侧：`测速中…`、`123 ms` 或 `失败`。延迟颜色按 `<300ms` / `<800ms` / 更高分档。测速请求走内嵌内核自己的 health probe，不是 TUI 自行发起的 HTTP 请求。

### 鼠标

- 点击顶部标签页直接切换页面。
- 在订阅、规则、资源、连接列表中点击行选中；内核、DNS、嗅探设置页也可以点击字段行选中，再按 `Enter` 编辑。
- 代理组页面是树形列表：点击组头展开节点，点击节点行直接切换节点。
- 滚轮在订阅、代理组、规则、资源、连接列表、设置页和弹窗中滚动视图，不改变当前选中项；`PageUp`/`PageDown` 也按页滚动视图。方向键、Home/End 移动选中项，并自动把它滚入视图。日志页滚轮滚动日志。
- 需要选择终端文本时，按住 `Shift` 再拖动（终端自身的鼠标捕获绕行方式）。

### 代理连接 TLS / 证书校验

订阅里的每个节点通常有自己的 `tls:` 和 `skip-cert-verify:`。新增订阅时可以设置两个选项，之后在订阅列表按 `t` 打开同一组设置：

| 设置 | 模式 | 行为 |
| --- | --- | --- |
| 代理TLS | 跟随 | 使用订阅节点自身的 `tls:` 字段（默认） |
|  | 开启 | 覆盖该订阅导入节点的 `tls: true` |
|  | 关闭 | 覆盖该订阅导入节点的 `tls: false` |
| 证书校验 | 跟随 | 使用订阅节点自身的 `skip-cert-verify:`（默认） |
|  | 校验 | 覆盖为 `skip-cert-verify: false` |
|  | 跳过 | 覆盖为 `skip-cert-verify: true` |

覆盖只作用于订阅贡献的节点：

- 传输层 `tls` 只对 HTTP、SOCKS5、VLESS、VMess 生效。
- `skip-cert-verify` 对 HTTP、SOCKS5、VLESS、VMess、Trojan、AnyTLS、Hysteria2 生效。
- **AnyTLS / Trojan / Hysteria2 是 TLS-only 协议**，不能关闭传输层 TLS；连接这类代理服务器时，可切换的是“证书校验”。如果证书是自签的，选择“跳过”。

覆盖值保存在订阅的扩展字段中：

```yaml
subscriptions:
  - name: example
    url: https://example.com/subscription.yaml
    x-meow-tui-proxy-tls: on       # on / off；缺省为跟随
    x-meow-tui-cert-verify: skip   # verify / skip；缺省为跟随
```

恢复“跟随”时会先刷新订阅，让 meow-rs 重新载入节点原始值，再移除覆盖。每次自动或手动刷新后，meow-tui 都会重新应用这些覆盖。

### YAML 覆写

规则页按 `o` 打开全屏 YAML 覆写编辑器。编辑器带行号、语法高亮、垂直/水平滚动和硬件光标，支持终端括号粘贴（bracketed paste）。

覆写片段会按 Mihomo Party 的风格深度合并到当前配置：

- `key: value`：标量或数组直接替换；两边都是映射时递归合并
- `key!:`：强制替换整个值，不再递归
- `+key:`：把数组前置插入已有数组
- `key+:`：把数组追加到已有数组

```yaml
+rules:
  - DOMAIN-SUFFIX,example.com,DIRECT

dns!:
  enable: false
  listen: 127.0.0.1:1053
```

`Ctrl+S` 应用，`Esc` 取消。应用时会先保存一份草稿到配置目录下的 `override.yaml`；即使内核拒绝，下次打开仍会恢复。应用成功后内核会保存合并后的配置，因此原文件中的 YAML 注释会被规范化掉。

规则页的 `O` 打开规则文件管理器。

### 规则文件

规则页按 `O` 打开规则文件管理器。每个文件有独立的名称、开关和内容：

- `空格`：启用 / 停用
- `a`：新建（默认停用）
- `e` 或 `Enter`：编辑内容（行号、语法高亮、括号粘贴）
- `r`：重命名
- `d`：删除
- `J` / `K`：调整顺序

启用的文件按列表顺序合并，用合并后的规则**替换**当前 `rules:`。内容支持纯文本（每行一条规则，`#` 注释）或 `+rules:` / `rules:` 的 YAML 片段。修改开关、顺序或内容后会自动应用。

文件保存在配置目录的 `rule-files/<id>.txt`，索引在 `rule-files.json`。如果所有文件都停用，当前规则保持不变。

覆写修改端口、控制接口等启动项后，仍需按 `R` 重启内核（后台模式使用 `stop/start`）才会重新绑定。

## 配置与持久化

TUI 的内核设置、DNS 覆写、嗅探修改会读取当前配置文件（默认 `%APPDATA%\meow-tui\config.yaml`）、
修改对应段落，再通过 `PUT /configs` 提交给 meow-rs。meow-rs 的 `PUT /configs` 只切换运行时文档，因此 TUI 随后调用 `POST /api/config/save` 写回文件。
订阅接口会自行持久化；代理组、规则等变更也由 TUI 在成功后统一保存，保证下次启动仍然是同一份状态。

端口/监听地址变更后按 `R` 重启内核即可重新绑定；模式、日志级别等可以即时生效。

## 构建特性

当前默认启用的协议/入站：

- Shadowsocks（含 simple-obfs）、Trojan、VLESS、VMess、Snell、AnyTLS
- 混合入站（HTTP/SOCKS5）
- DNS Server、DoT/DoH

未默认启用的能力可以按需打开：

```bash
# Hysteria2/QUIC、XTLS Vision、mux、WireGuard、DoQ/HTTP3 DNS
cargo build --release --features full-protocols
```

### 二进制体积

完整 release 构建（默认协议）在 Windows 上约 **19.8 MB**。这仍然远大于普通 ratatui 程序，因为 meow-rs 内核、BoringSSL、tokio/axum 等都被静态链接进了同一个可执行文件。

`[profile.release]` 已启用 LTO、单 codegen unit 和 `opt-level = "s"`；`opt-level = "s"` 也会让 BoringSSL/AWS-LC 以 `MinSizeRel` 构建，这是体积下降的主要原因。

如果只使用一种协议，可以关闭其余协议特性：

```bash
# 仅 AnyTLS：去掉 Shadowsocks、AWS-LC 和其他协议实现
cargo build --release --no-default-features --features anytls
```

这样会明显减小体积，但配置里不能再使用未启用的协议。当前默认构建已包含 SS / SS-Obfs / Trojan / VLESS / VMess / Snell / AnyTLS，通常无需额外参数。

TUN/TProxy 入站仍需要在 `Cargo.toml` 中给 `meow-listener` / `meow-api` 增加
`listener-tun` / `listener-tproxy` feature，并补齐相应的平台驱动与管理员权限；本 TUI 的启动编排目前只启动了
mixed/http/socks 入站。

## 目录

```
src/
├── main.rs            CLI、日志初始化、运行时
├── core/              meow-rs 内核编排（库集成）
├── api/               同进程 REST 客户端与 YAML 编辑
├── form.rs            内核/DNS/嗅探表单与 YAML 应用逻辑
├── app/               应用状态、事件、输入、弹窗
└── ui/                ratatui 页面与主题
```

## 备注

- TUI 通过 loopback REST 控制内核，不依赖 `meow` 可执行文件。
- 如果配置里设置了 `secret`，TUI 会自动带 `Authorization: Bearer`。
- 不支持的监听类型（例如当前构建没有 TUN feature 的 `tun:`）会被标记为“未启动”，不会拖垮整个 TUI。
