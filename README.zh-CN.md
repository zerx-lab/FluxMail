<div align="center">

<img src="assets/icon/square.png" width="112" alt="FluxMail 图标">

# FluxMail

**全平台原生邮件客户端：一个 Rust 引擎，一套协议，外壳中没有 Web 视图。**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-dea584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
![NSH 0.11](https://img.shields.io/badge/NSH-0.11-3b5bdb?style=flat-square)
[![Platforms](https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux%20%C2%B7%20Android%20%C2%B7%20iOS-native-1f2937?style=flat-square)](#平台)
![Status](https://img.shields.io/badge/status-early%20development-f59f00?style=flat-square)

[English](README.md) · 简体中文

[功能](#功能) · [快速开始](#快速开始) · [架构](#架构) · [配置](#配置) · [MCP 服务](#mcp-服务) · [扩展界面](#扩展界面) · [开发](#开发)

<br>

<img src="assets/providers/gmail.svg" height="26" alt="Gmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/outlook.svg" height="26" alt="Outlook">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/icloud.svg" height="26" alt="iCloud">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/yahoo.svg" height="26" alt="Yahoo">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/fastmail.svg" height="26" alt="Fastmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/proton.svg" height="26" alt="Proton">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/qq.svg" height="26" alt="QQ 邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/netease.svg" height="26" alt="网易邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/foxmail.svg" height="26" alt="Foxmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/aliyun.svg" height="26" alt="阿里邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sina.svg" height="26" alt="新浪邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sohu.svg" height="26" alt="搜狐邮箱">

<sub>内置服务商预设，其余邮箱通过 autoconfig、DNS SRV/MX 与 Autodiscover 自动发现。</sub>

</div>

<br>

## 功能

<table>
<tr>
<td width="50%" valign="top">

### 支持所有邮件协议
IMAP、POP3、JMAP、Gmail REST 与 Microsoft Graph,经 SMTP 或原生接口发信。服务器支持时实时推送，所有协议均增量同步。

</td>
<td width="50%" valign="top">

### 一次登录
输入地址即可自动发现服务器。Google、Microsoft、Yahoo 支持 OAuth,Microsoft 还支持设备码登录。凭据保存在系统钥匙串中；开启配置同步后，Gmail 和 Outlook 的登录授权由 FluxMail 服务器加密保管，供你的其他设备使用。

</td>
</tr>
<tr>
<td valign="top">

### 默认保护隐私
屏蔽脚本与跟踪像素，远程图片按需加载。校验 DKIM、SPF、DMARC、ARC 与 BIMI。一键退订仅在签名验证通过后提供。官方构建可能每天发送一次匿名使用统计(随机编号、系统、架构、版本),可在设置中关闭。登录 FluxMail 账号后可自选同步邮箱配置：不含密码与邮件，云端加密保存，管理员可以查看。

</td>
<td valign="top">

### 端到端加密
OpenPGP(PGP/MIME、Autocrypt、WKS)与 S/MIME,支持 LDAP 证书查询，全部纯 Rust 实现。

</td>
</tr>
<tr>
<td valign="top">

### 发信可控
撤销发送、定时发送(服务器支持时由服务器暂存)、模板、签名与多身份。通过 Sieve 或服务商 API 管理服务器端规则与自动回复。

</td>
<td valign="top">

### 收件箱井然有序
会话视图、全文搜索、保存的搜索，以及会向你学习的本地垃圾邮件过滤。可置顶、暂放或静音邮件，筛选新发件人，按分类、发件人或域名分组，并决定谁的来信可以提醒你。
附件中心可按文件名、联系人和主题查找附件。已建立索引的附件离线也能查找；信息不全时可刷新重试，或点“获取附件信息”下载尚未下载的邮件，一次补全附件列表。“检查更早的邮件”会查找仍只在服务器上的邮件，附件加入同一个列表，只记录名称和大小；可随时停止，下次继续时不重复检查，预览、打开或保存时才获取那封邮件；POP3 账户不支持。展开同一封邮件中的其他文件，连续预览、回到原信，或在桌面批量保存。桌面端按住鼠标拖过文件即可拖选，按住 Ctrl 或 Cmd 拖动可追加选择。需要确认的附件较多或较大时，会分批询问。

可用筛选面板，也可组合输入 `合同 type:pdf size:>10MB from:张三 to:李四 after:2026-01-01 is:local`。最近使用显示本机最近用过的 50 个附件。清除记录不会删除邮件或文件。

收到的附件、附件中心里的文件和写信时尚未发出的附件都能预览：PDF、OFD，Office(含旧版 `.doc`、`.xls`、`.ppt`)、OpenDocument、RTF，图片(含 TIFF、Photoshop)，音频、视频，邮件(`.eml`、`.msg`)、日历、联系人，文本与代码，以及 ZIP、7z、RAR、TAR 压缩包。旧版 Office、演示文稿和 RTF 只显示文字，不还原版式。

写信时从回形针菜单进入附件中心，可以复用历史附件。也可在附件中心勾选文件，用所选附件新建空白邮件，不带入原信的收件人、主题和正文，不会自动发送。跨账户添加时请核对来源和发件身份。邮件大小以发件服务器的限制为准，包含编码开销；限制未知时，大邮件会先提示再由你决定是否继续。

已缓存的文件可能被自动清理。选择「保留在本地」可避免自动清理，取消保留后文件重新由缓存管理。中途停止不再下载其余文件。保留的文件仍属于原信，删除或替换原信、移除账户，或邮件服务器重建文件夹，都可能移除文件。如需独立备份，请另存。

</td>
</tr>
<tr>
<td valign="top">

### 通讯录随处同步
CardDAV、JMAP Contacts、Google People 与 Outlook 联系人，双向同步。

</td>
<td valign="top">

### 数据随身带走
将所选邮件、文件夹或账户导出为 mbox 或 Maildir，可按日期、发件人、状态和附件筛选，并包含仅在服务器上的邮件；也可导入 mbox、eml 或 Maildir。备份包含设置、规则与联系人；私钥只在你选择时加入，并用口令保护。绝不包含密码或令牌。

</td>
</tr>
</table>

发件人的 HTML 保持原样：不在邮件上套主题，宽版式自动缩放适配。支持浅色、深色与跟随系统主题及强调色调色板，macOS 与 Windows 11 原生窗口玻璃效果，手机上的磨砂菜单与通知，英文与简体中文界面，所有操作均可通过键盘完成。

## 平台

| 平台 | 后端 | 状态 |
|---|---|---|
| macOS | AppKit | ✓ |
| Windows | Win32 | ✓ |
| Linux | GTK 4 | ✓ |
| Android | 原生 Android UI | ✓ |
| iOS | UIKit | ✓ |
| Web | 经 WebSocket 连接远程引擎 | 计划中 |

## 快速开始

**环境要求:** Rust(edition 2024)、与 `nsh-*` crate 同版本(0.11.0)的 `nsh` CLI,以及 [`cargo-nextest`](https://nexte.st)。Linux 上需安装 GTK 4 与 WebKitGTK 6.0 的开发库(Debian 和 Ubuntu 上为 `libgtk-4-dev` 与 `libwebkitgtk-6.0-dev`);应用运行时同样需要 WebKitGTK 6.0。

```sh
git clone https://github.com/zerx-lab/FluxMail.git
cd FluxMail

cargo run          # 直接从 Rust 根启动原生桌面窗口
nsh run            # 经 NSH 运行同一应用;可加 --target ios | android | macos | linux | windows
```

为当前系统构建安装包，需要 [Task](https://taskfile.dev) 与 [Bun](https://bun.sh):

```sh
task package                  # 发布配置，完整优化，产物在 .nsh/out
task package -- --fast        # 关闭 fat LTO，编译快得多，供本地试用
```

| 系统 | 安装包 | 另需 |
|---|---|---|
| macOS | `.dmg`，内含已签名的应用 | 签名证书(可用 `FLUXMAIL_SIGN` 指定)；没有证书时使用 ad hoc 签名，只能在本机打开 |
| Windows | `FluxMail-setup.exe`，按用户安装，无需管理员权限 | [Inno Setup 6](https://jrsoftware.org/isinfo.php):`winget install JRSoftware.InnoSetup` |
| Debian、Ubuntu / Fedora、openSUSE | `.deb` / `.rpm` | |
| Arch | `.pkg.tar.zst` | `base-devel` |

没有 Task 时运行 `bun scripts/package.ts`。移动端用 `nsh package --target ios` 或 `android` 打包。

应用自始至终由 Rust 与原生代码构成:`cargo run`、`nsh run` 与 `nsh package` 挂载根组件时不启动 JavaScript VM。

## 架构

UI 从不直接与邮件服务器通信。它只说一套小巧、与传输无关的协议，由引擎应答。

```mermaid
flowchart LR
    UI["UI 页面<br/>src/pages"] --> Store["Store<br/>src/store"]
    Store -->|"Query / Command"| Backend{{"Backend"}}
    Backend -->|"事件流"| Store
    Backend --> Local["LocalBackend<br/>进程内引擎"]
    Backend -.-> Remote["远程后端<br/>WebSocket(计划中)"]
    Local --> Engine["fluxmail-engine"]
    Engine --> Storage[("SQLite")]
    Engine --> Keychain["系统钥匙串"]
    Engine --> Drivers["IMAP · POP3 · JMAP<br/>Gmail · Graph · SMTP"]
```

- **`fluxmail-proto`** 定义所有 `Query`、`Command` 与 `Event`。它可编译到 `wasm32`,Web 或云端宿主可原样复用。
- **`fluxmail-engine`** 为每个账户运行一个 worker,按序应用事件，只依赖 trait:存储、凭据、连接器与文件。
- **事件是写入 UI 状态的唯一路径。** 命令从不乐观更新列表。

<details>
<summary><b>工作区 crate</b></summary>
<br>

| Crate | 职责 |
|---|---|
| `fluxmail-proto` | 所有客户端与宿主共享的 ID、值类型、查询、命令与事件 |
| `fluxmail-engine` | 账户 worker、同步、发件箱、MIME、规则、垃圾邮件过滤、通讯录、导出与备份 |
| `fluxmail-store-sqlite` | 基于 SeaORM 的本地数据库，迁移只增不改 |
| `fluxmail-imap` · `fluxmail-pop3` | 自行实现的 IMAP 与 POP3 客户端 |
| `fluxmail-jmap` · `fluxmail-gmail` · `fluxmail-graph` | HTTPS 邮件 API,含原生发信与通讯录 |
| `fluxmail-smtp` · `fluxmail-sieve` | SMTP 发信与 ManageSieve 规则 |
| `fluxmail-carddav` · `fluxmail-ldap` | CardDAV 通讯录与 LDAP 目录 |
| `fluxmail-oauth` | PKCE 登录、回环重定向、设备码与令牌刷新 |
| `fluxmail-crypto` | OpenPGP、S/MIME 与 Autocrypt |
| `fluxmail-mailauth` | DKIM、SPF、DMARC、ARC 与 BIMI |
| `fluxmail-autoconfig` | 服务商预设、autoconfig、ISPDB、JMAP 探测、DNS SRV/MX 与 Autodiscover |
| `fluxmail-net` | 基于 TCP 与 rustls 的传输层，含超时与取消 |
| `fluxmail-translate` | 邮件翻译服务 |
| `fluxmail-host` | 用本机原生服务组装引擎，供应用与 MCP 服务共用 |
| `fluxmail-mcp` | MCP 服务，独立的程序 |

</details>

完整架构见 [`AGENTS.md`](AGENTS.md),设计系统见 [`DESIGN.md`](DESIGN.md)。

## 配置

密码账户无需配置。OAuth 登录需为每个服务商注册应用，注册信息不进入版本库。

```sh
export FLUXMAIL_OAUTH_CLIENTS='{
  "google":    { "client_id": "…", "client_secret": "…" },
  "microsoft": { "client_id": "…" },
  "yahoo":     { "client_id": "…", "client_secret": "…" }
}'
```

缺少某项只会禁用该服务商的登录。

FluxMail 账号、配置同步与匿名统计需要 FluxMail 服务。调试构建默认连接 `https://cloud.fluxmail.cn`，且不向它上报统计；构建时设 `FLUXMAIL_CLOUD_URL=http://127.0.0.1:8090` 则改连本机服务。发布构建只在打包时设置了 `FLUXMAIL_CLOUD_URL` 才包含这些功能，例如 `FLUXMAIL_CLOUD_URL=https://… task package`，发布流程从同名的仓库变量读取。Google 与 Microsoft 账户都经该服务登录，有没有 FluxMail 账号都一样，用的是服务自己的网页应用注册；上面的注册信息用于其他服务商，以及服务不可用时的 Google 与 Microsoft 登录。

<details>
<summary><b>注册信息来源</b></summary>
<br>

取找到的第一个来源，多个来源不会合并。

1. 运行时的 `FLUXMAIL_OAUTH_CLIENTS`。
2. 编译时的 `FLUXMAIL_OAUTH_CLIENTS`,嵌入发布构建。
3. 仓库根目录的 `oauth.local.json`(仅 debug 构建，已被 git 忽略)。

每项都需要 `client_id`。Google 与 Yahoo 还需要 `client_secret`;Microsoft 可选填 `tenant`。

</details>

<details>
<summary><b>重定向</b></summary>
<br>

登录默认监听一个空闲的回环端口。每项也可改为设置以下**其一**:

- `loopback_port`:固定端口，用于要求重定向地址精确匹配的服务商。
- `redirect_uri`:私有 scheme 或 `https` 地址，由宿主应用接收后传给 `CompleteAuthorization`。

</details>

<details>
<summary><b>服务商设置</b></summary>
<br>

- **Google**:在 OAuth 客户端所属的 Cloud 项目中启用 [Gmail API](https://console.cloud.google.com/apis/library/gmail.googleapis.com),如需通讯录再启用 [People API](https://console.cloud.google.com/apis/library/people.googleapis.com)。使用邮箱的主地址登录。没有注册信息时，可在 Google 表单中改用[应用专用密码](https://myaccount.google.com/apppasswords),邮件经 IMAP 和 SMTP 收发。
- **Microsoft**:授予委托权限 `Contacts.ReadWrite`,共享邮箱另需 `Contacts.ReadWrite.Shared`。
- 在申请通讯录权限之前登录的账户，邮件不受影响;重新登录即可启用通讯录。

</details>

## MCP 服务

`fluxmail-mcp` 让 AI 代理通过 [Model Context Protocol](https://modelcontextprotocol.io) 读取、搜索和发送邮件。它使用同一个引擎，但是独立的程序：无需运行客户端，账户、数据库与钥匙串条目也都是自己的。

```sh
cargo build --release -p fluxmail-mcp
```

在 MCP 客户端中注册:

```json
{
  "mcpServers": {
    "fluxmail": {
      "command": "/path/to/fluxmail-mcp",
      "args": ["serve", "--files-dir", "/path/to/shared/files"]
    }
  }
}
```

然后让 AI 配置邮箱，例如"帮我添加邮箱 you@example.com"。服务器会自动查找，浏览器会打开一个登录页面。密码从该页面直接交给邮箱服务商并存入系统钥匙串，AI 看不到。

| 邮箱 | 页面需要什么 |
|---|---|
| QQ、163、126、iCloud | 授权码或应用专用密码，页面会提示在哪里获取 |
| Gmail、Outlook、Yahoo | 服务商自己的登录页，需要 [OAuth 注册信息](#配置) |
| 没有注册信息的 Gmail | 应用专用密码，告诉 AI 使用它即可 |
| 其他邮箱 | 密码;找不到服务器时，把 IMAP 或 POP3 以及 SMTP 服务器告诉 AI |

在终端里用 `fluxmail-mcp account add` 也可以完成同样的配置，见 `fluxmail-mcp account --help`。

| 工具 | |
|---|---|
| 账户 | `add_account` `sign_in_account` `remove_account` |
| 读取 | `list_accounts` `list_mailboxes` `list_messages` `search_messages` `read_message` `read_thread` `get_attachment` `sync_mail` `list_outbox` |
| 发送 | `send_message` `cancel_outgoing` |

- `--read-only` 不提供发送类工具和 `remove_account`。
- `--files-dir` 是附件唯一可读取和保存的目录;不设置则不接触任何本地文件。
- 所有会话共用一个持有引擎的后台进程。最后一次请求十分钟后，且没有待发邮件时，它会自行退出。

> [!WARNING]
> 邮件内容由陌生人书写，可能试图指使代理。请在 MCP 客户端中保留对 `send_message` 的确认，或使用 `--read-only`。

## 扩展界面

Rust 根不带 JS VM。动态版本 `App.tsx` 从 TSX 挂载同样的原生模块，并在同一引擎之上加入可热替换的扩展。

```tsx
import { mount, Text } from "nsh";
import { App, ExtensionSlot, WorkspacePlace } from "fluxmail/native";

mount(() => (
  <App>
    <ExtensionSlot slot="titlebarEnd" id="acme.status" render={() => <Text>Synced</Text>} />
    <WorkspacePlace id="acme.automations" label="Automations" render={() => <Text>Rules</Text>} />
  </App>
));
```

- **模块**:用 `MailListModule`、`MailReaderModule`、`ComposeModule` 等部件组合应用。
- **插槽与表面**:用 `ExtensionSlot` 注入命名插槽，用 `SurfaceOverride` 整面替换。
- **隔离**:每个扩展各自捕获错误，并在卸载或热重载时自行清理。

运行 `nsh dev App.tsx` 获得约 120 ms 的热重载。`nsh check` 会重新生成 `.nsh/types/fluxmail/native.d.ts` 中的类型声明。

<details>
<summary><b>发布签名的 UI 更新</b></summary>
<br>

更新默认关闭。打包 `App.tsx` 之前，在 `nsh.json` 中设置 `updater.url`、`updater.publicKey` 与 `updater.packages.roots`,并用 `nsh certify` 为应用 `id` 认证发布密钥。根密钥须离线保存。

```sh
# 构建号必须大于已安装应用及此前所有包。
nsh publish App.tsx --build 2 --key release.secret --cert release.cert -o ui-2.nshpkg
nsh verify ui-2.nshpkg --root root.pub
nsh update-manifest --entry App.tsx --package ui-2.nshpkg --key manifest.secret
```

包、清单与签名须一同发布。应用会暂存验证通过的包供下次启动使用，失败时回退到上一个正常的 UI。新的原生 API 仍需发布新的二进制。

> [!WARNING]
> 包可以调用原生邮件桥。只发布第一方版本：模块边界不是沙箱。

</details>

## 开发

```sh
cargo lint      # 对所有 crate 与 target 运行 clippy,警告视为错误
cargo nt        # 经 cargo-nextest 运行全部测试
nsh check       # cargo check,再对 TSX 做类型检查
nsh test        # cargo test,再跑 headless *.test.tsx 测试
cargo fmt
```

> [!TIP]
> 推荐使用 NSH 开发所用的 Cargo 分支 [huacnlee/cargo](https://github.com/huacnlee/cargo) 构建。它在各项目与工作树间只构建一次依赖，并将缓存控制在大小上限内。
>
> ```sh
> curl -fsSL https://huacnlee.github.io/cargo/install.sh | sh
> ```

贡献者提交改动前，请先阅读 [`AGENTS.md`](AGENTS.md) 了解约定、lint 规则与测试布局。

## 开源协议

FluxMail 采用 [GNU Affero 通用公共许可证 v3.0](LICENSE)（`AGPL-3.0-only`）。分发修改版，或通过网络向他人提供修改版服务时，必须以相同协议向其提供源代码。
