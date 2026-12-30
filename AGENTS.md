# Repository Guidelines

## Project Overview

FluxMail:全平台邮件客户端(PC: macOS/Windows/Linux;Android;Web),基于 NSH 0.11(Native Shell,Rust 模式)。
核心目标:**邮件引擎与 UI 解耦**。UI 只说协议(`fluxmail-proto` 的 Query/Command/Event),不认识引擎实现与传输。

判断功能是否已经落地,查 `fluxmail-proto`、对应引擎实现和页面调用者。界面设计见 `DESIGN.md`。

## Architecture & Data Flow

```
UI 页面 (src/pages) ─▶ store (src/store,私有 signal) ─▶ dyn Backend (src/backend)
                                                         ├─ LocalBackend(原生):进程内 Arc<Engine>,调用经 nsh `blocking`
                                                         └─ 远程后端(未实现):WebSocket 传同一套 proto 枚举
Engine (crates/fluxmail-engine) ─┬▶ dyn Storage   ─▶ SqliteStorage (crates/fluxmail-store-sqlite)
                                 ├▶ dyn Secrets   ─▶ Keychain (crates/fluxmail-host/src/keychain.rs,系统钥匙串)
                                 ├▶ 账户驱动：IMAP、POP3、JMAP、Gmail REST 或 Microsoft Graph
                                 └▶ 宿主服务：SMTP、ManageSieve、OAuth、加密、退订、服务器发现与文件读写(`Files`,导出/导入/备份)
每个已配置账户有独立 worker。worker 通过 Driver 同步，轮次间处理正文、附件和搜索请求。支持推送的驱动可开启独立监听连接。
Engine::subscribe() ─▶ async_channel<Event> ─▶ store 在 nsh `spawn` 中应用事件
```

|crate / 目录|职责|依赖限制|
|---|---|---|
|`crates/fluxmail-proto`|跨传输的 ID、配置、邮件值类型和 `Query`/`Response`/`Command`/`Event`。二进制内容在 JSON 中用 base64|**必须能编译到 wasm32**，不能依赖线程、socket 或文件系统|
|`crates/fluxmail-engine`|按账户运行驱动。通过存储、钥匙串、连接器等 trait 实现同步、队列、MIME、账户服务，按应用顺序广播事件。过滤规则按账户选宿主(服务器接口、FluxMail 自写的 Sieve 脚本或无，见 `engine/rules.rs`);本地贝叶斯垃圾邮件过滤：分类器在 `junk.rs`,训练与到达筛选在 `engine/junk.rs`;通讯录同步按账户选来源(CardDAV 设置优先，否则账户邮件服务器自带的通讯录，见 `engine/contacts/sync.rs`);mbox/Maildir 导出与导入、备份还原经注入的 `Files` 按块读写(`engine/transfer/`、`engine/backup.rs`)|禁止依赖 NSH 或具体协议 crate。阻塞调用移到工作线程，持存储锁时不得访问网络或钥匙串|
|`crates/fluxmail-store-sqlite`|`Storage` 的 SQLite 实现,经 SeaORM(`sea-orm-sync`,rusqlite 驱动;连接 `!Send`,跑在专属 `fluxmail-sqlite` 线程)。实体在 `src/entity/` 是代码侧的表结构;`migrate.rs` 的 `MIGRATIONS` 按 `PRAGMA user_version` 只增迁移,拒绝更新版本的库,迁移前 `quick_check` + `VACUUM INTO` 备份;debug 构建迁移后再跑 SeaORM schema sync(只增),release 只跑迁移;原始正文在 `message_bodies` 表|`rusqlite` 版本必须与 `sea-orm-sync` 所用一致(`libsqlite3-sys` 只能有一份),bundled|
|`crates/fluxmail-rtf`|读出 RTF 的文字或其中封装的 HTML,供引擎读邮件正文、app 预览附件|无依赖;代码页解码由调用方传入|
|`crates/fluxmail-net`|TCP 连接、TLS、超时和中断，供行协议共用|rustls + ring + webpki-roots。移动端避免 aws-lc|
|`crates/fluxmail-imap`、`fluxmail-pop3`|自行解析 IMAP 与 POP3 协议。IMAP 按能力协商增量同步和扩展。POP3 用 UIDL 跟踪下载|只在完成 TLS 或 STARTTLS/STLS 后发送凭据|
|`crates/fluxmail-jmap`、`fluxmail-gmail`、`fluxmail-graph`|用不透明远端 ID 和状态串同步，原生接口提交邮件;各自的联系人接口(JMAP Contacts、Google People、Graph contacts)经 `StoreConnector::address_book` 转成 vCard 交给引擎|实现引擎的 `StoreConnector`、`StoreSession` 与 `AddressBookSession`|
|`crates/fluxmail-carddav`|CardDAV(RFC 6352)通讯录同步:发现、`sync-collection` 或 ctag/etag 增量、`PUT`/`DELETE` 带 `If-Match`/`If-None-Match`|实现引擎的 `AddressBookConnector` 与 `AddressBookSession`;凭据只发往账户配置的那台主机,重定向与 `href` 指向别处即拒绝|
|`crates/fluxmail-smtp`、`fluxmail-sieve`|SMTP 投递与服务器规则管理|通过引擎的 `Submitter`、`SieveConnector` 注入|
|`crates/fluxmail-oauth`、`fluxmail-crypto`|PKCE 和本地回调、刷新令牌，以及 OpenPGP、S/MIME、Autocrypt|凭据和私钥经 `Secrets` 存储|
|`crates/fluxmail-autoconfig`|服务商预设、Mozilla autoconfig 与 ISPDB、JMAP 探测、DNS SRV/MX 和 Microsoft Autodiscover|验证端点与传输安全，区分密码与 OAuth 登录|
|`crates/fluxmail-mailauth`|DKIM 验证与签名、SPF(RFC 7208)、DMARC、ARC、BIMI 与 Authentication-Results 信任判定|DNS 经注入的解析器;只信任接收方自己的 Authentication-Results|
|`crates/fluxmail-ldap`|最小 LDAPv3 客户端(BER、简单 bind 与 SASL EXTERNAL、分页 search、RFC 4515 过滤模板、引用追随),供 S/MIME 证书目录与地址查询|实现引擎的 `DirectoryConnector`;明文连接拒绝发送密码与客户端证书;引用只对同主机携带凭据,异主机仅匿名目录追随,最多 3 跳|
|`crates/fluxmail-host`|组装 `Services` 并打开 `Engine`,供 App 与 `fluxmail-mcp` 共用;`Keychain` 是 `Secrets` 的系统钥匙串实现(各平台 keyring-core 存储),服务名由宿主程序给出|禁止依赖 NSH;一个数据库同时只能有一个引擎(worker 只在进程内互斥领取发件),各程序用自己的数据库与钥匙串服务名|
|`crates/fluxmail-mcp`|独立的 MCP 服务程序:`serve` 走 stdio 提供账户、查询、搜索、发信工具,`account` 在终端管理账户,二者共用 `accounts.rs`,密码经 `Person` 由终端或本机回环网页(`page.rs`)输入,隐藏的 `daemon` 持有唯一引擎,各会话经回环 socket + 令牌用 proto 与它通信(`ipc.rs`)|禁止依赖 NSH;标准输出只写协议;账户、数据库(`fluxmail-mcp/mail.sqlite`)与钥匙串(`FluxMail MCP`)同 App 分开;凭据不得出现在工具参数或结果里|
|`src/backend/`|`Backend` trait(非 Send 的 boxed future + 事件 receiver);`local.rs` 仅原生,经 `fluxmail-host` 打开引擎|唯一认识引擎实现的 app 层|
|`src/store/`|跨页共享状态唯一所有者;事件是修改列表的唯一路径(命令不做乐观更新);提供原始协议桥(`query_raw`/`send_raw`/`subscribe_events`)|只经 `Backend`|
|`src/extensions.rs`|模块化 UI 注册表:命名插槽(`SlotId`)、整面热替换(`SurfaceId`)、动态工作区标签页、动态设置分区、动态命令面板项与 `catch_error` 故障隔离|纯响应式注册表,不耦合具体页面实现|
|`src/ui/`|主题/动效 token、styled 控件与可扩展标签(`UiLabel`)|只用 `nsh_base` 行为 + `theme()`|
|`src/pages/`|零横向耦合的独立 UI 功能模块:统一从 ambient context 读取 `Store`/`Nav`/`Preferences`/`Extensions`,邮件三栏经 `MailWorkspace` 协作,每个表面接入 `SurfaceId` 热替换与 `SlotId` 插槽|只用 `src/ui/` 控件,只经 store/context,禁止兄弟页面互调内部实现|
|`src/bridge.rs`|`#[native_module("fluxmail/native")]` 导出:独立可组合 UI 模块(`AppProvider`、`MailModule`、`MailListModule`、`MailReaderModule` 等)、声明式热插拔组件(`ExtensionSlot`、`SurfaceOverride`、`WorkspacePlace`、`SettingsSectionExt`、`CommandExt`)与协议桥(`FluxMailStore`、`FluxMailNav`、`FluxMailPrefs`、`ExtensionHost`)|支撑纯 Rust 零 VM 运行、TSX 120ms HMR 与签名 `.nshpkg` 动态 UI 热更新|

扩展点(新增时按此落位,不预建空壳):

- **Web**:新增远程 `Backend` 实现(nsh `fetch` + websocket,wasm32),替换 `src/backend` 的 `compile_error!`。根 `Cargo.toml` 的 `nsh-platform-macos` 比 linux/windows 少 `net`、`sound` feature,用 NSH 网络前先补上。
- **云端**:服务端不开源,在同级私有仓库 `../FluxMailCloud`(Go 服务 + React 管理后台),管 FluxMail 账号、匿名使用统计和用户自愿同步的邮箱配置,并替用户登录 Gmail 与 Outlook(开启同步的邮箱由服务端保管刷新令牌，App 只拿访问令牌；其余的不需要 FluxMail 账号，刷新令牌留在本机，换令牌时经过服务端但不保存)，不经手邮件和邮箱密码。App 侧是 `src/cloud.rs`(HTTP 与钥匙串令牌)、`src/store/cloud.rs`(状态与每日上报)、`src/store/cloud/sync.rs`(同步轮次与逐邮箱选择)、设置「账户」里的 FluxMail 账号(`SettingsSection::Cloud`)和「关于」里的统计开关;合并在引擎的 `engine/backup/sync.rs`,已有账户的服务器设置永不被云端改写;Google 与 Microsoft 登录都由 `fluxmail-oauth` 的 `CloudAuthorizer` 走服务端(`fluxmail-mcp` 也是),服务端不可用时才用 `FLUXMAIL_OAUTH_CLIENTS` 或 `oauth.local.json` 里自己的客户端;共享的登录在钥匙串里存 `fluxmail-cloud:<id>` 句柄而非刷新令牌,未共享的存 `fluxmail-lone:<地址> <刷新令牌>`,本机没有可用授权时引擎经 `Authorizer::held` 取用其他设备已有的;调试构建默认连正式服务 `https://cloud.fluxmail.cn`(不上报统计),调试服务端时用 `FLUXMAIL_CLOUD_URL=http://127.0.0.1:8090 cargo run` 改连本机(令牌、同步状态和统计编号与正式服务分开存;服务在 `../FluxMailCloud` 自行启动,本项目不代为启动),发布构建只在打包时设了 `FLUXMAIL_CLOUD_URL` 才启用,主机须在 `nsh.json` 与 `CAPABILITIES_JSON` 的 `network.hosts` 内。本机地址只在调试构建的 `CAPABILITIES_JSON` 里放行,`nsh run` 用 `nsh.json` 的名单,连不上本机服务。接口变动时两边一起改(服务端 `internal/server/client.go`)。上报内容只有 `Usage` 的四个字段,不得加入邮箱、邮件或账号信息。
- **协议增长**:先在 `fluxmail-proto` 加变体,再在 `Engine` 实现,最后 store/页面消费;每个 `Query` 对应同名 `Response` 变体。
- **Schema 变更**:先改 `src/entity/` 实体,再在 `MIGRATIONS` 末尾追加对应步骤,已发布步骤不改。debug 下 schema sync 会先把新表 / 新列加进开发库,但 release 只认迁移。用临时库运行 `migrations_produce_the_entity_schema`;开发库已有冲突列时保留原库,用新的临时库验证迁移。

## Key Directories

- `src/`:app crate(`nsh-app-fluxmail`,lib 名 `nsh_app_fluxmail`)。`lib.rs` UI 根 + native module,`main.rs` 桌面入口,`i18n.rs` 语言表。
- `crates/`:工作区成员(见上表)。
- `tests/`:app 的 Rust headless UI 测试(`nsh_testing::Headless`)。
- `locales/`:界面文字(`en.json`、`zh.json`);`theme.json` + `themes/`:主题基底与强调色调色板。
- `.omp/`:omp 的粘性规则(`RULES.md`)、TTSR 规则(`rules/`)、技能(`skills/`)与记忆(`memory/`)。**不要创建 `.omp/AGENTS.md`**:同深度时它会遮蔽本文件。
- `.config/nextest.toml`、`.cargo/config.toml`、`clippy.toml`:测试与 lint 配置。
- `.nsh/`(gitignore,生成物):runner 源码、打包产物、TSX 类型声明。勿手改。
- `assets/`:图标源文件与构建脚本。
- `website/`:官网,独立的 Bun 工程(Vite + TanStack Start + Tailwind),不属于 Cargo workspace,也不参与 `nsh check`。命令在该目录运行:`bun run dev`、`bun run check`、`bun run build`。线上由阿里云 ESA 函数和 Pages 托管(`https://fluxmail.cn`,配置在 `esa.jsonc`),`bun run deploy` 构建并直接发布到线上,凭据依次取自环境变量 `ALIBABA_CLOUD_ACCESS_KEY_ID`/`ALIBABA_CLOUD_ACCESS_KEY_SECRET`、aliyun CLI 当前 profile、`esa-cli login`(见 `scripts/esa.ts`,其他 esa-cli 命令用 `bun run esa <命令>`)。文案只写已落地的功能,简短直接;中英文各一份,在 `src/content/zh.ts` 与 `en.ts`,共同满足 `copy.ts` 的 `Copy` 类型;页面地址带 `/zh`、`/en` 前缀,无前缀地址由 `src/start.ts` 按语言跳转;图片由 `bun run assets` 从 `assets/` 生成。

## Development Commands

```sh
cargo lint                   # clippy --workspace --all-targets -D warnings(lint 门禁)
cargo nt                     # nextest run --workspace(超时/泄漏检测见 .config/nextest.toml)
cargo nextest run -p fluxmail-engine  # 单个 crate(`cargo nt` 别名自带 --workspace,不能这样缩小)
cargo nextest run --profile ci  # 生成 target/nextest/ci/junit.xml
cargo test --workspace --doc # nextest 不跑 doctest
nsh check                    # cargo check + 类型检查 App.test.tsx
nsh test                     # cargo test,再跑 *.test.tsx(headless)
nsh run                      # 本机后端;--target android | macos | linux | windows | ios
cargo run                    # 直接跑桌面原生后端
task package                 # 本机安装包(dmg / setup.exe / deb、rpm、pkg.tar.zst),见 scripts/package.ts;默认发布配置,-- --fast 关闭 fat LTO
cargo fmt
```

## Code Conventions & Common Patterns

- Rust edition 2024。组件 `#[component] pub fn PascalCase() -> impl IntoElement`;其余 snake_case。Rust `snake_case` 在 TSX 中为 `camelCase`。
- **安全基线(`[workspace.lints]`,每个 crate 写 `[lints] workspace = true`)**:`unsafe_code = forbid`;禁止 `unwrap`/`expect`/`panic!`/`todo!`/`unimplemented!`/`unreachable!`、下标与字符串切片(用 `get`)、有损 `as` 转换(用 `TryFrom`)、`print!`/`dbg!`(用 `log`);禁用 `std::thread::sleep`、`Instant::now`、`SystemTime::now`(注入时钟或用 `nsh_core::time`)。例外只能 `#[expect(lint, reason = "…")]`,禁止裸 `#[allow]`。
- 测试可 `unwrap`(`clippy.toml`)。集成测试文件(`tests/*.rs`)首行 `#![cfg(test)]`,否则非 `#[test]` 的辅助函数不享受该豁免。
- **组件只运行一次**:随状态更新的值传闭包或 signal。组件体里直接读 signal 得到的是快照。
- **单一状态所有者**:页面草稿是页面内 signal;跨页共享状态放 store(私有 signal + 公开方法)。
- **颜色只用主题 token**,禁止裸 hex/rgba;动效 token 与主题放一起。设计系统与每屏动效清单见 `DESIGN.md`。
- **界面文字只走 `tr("key")`**(`src/i18n.rs`),禁止字面量;新键同时加进 `locales/en.json` 与 `locales/zh.json`(`i18n.rs` 的测试要求两份键一致)。
- 页面只组合 `src/ui/` 中的控件;新外观先在 `ui` 加 variant。语义组件(Button、Menu、Dialog、Select、Sheet)不要用 `view()` 重造。
- 邮件列表等可增长集合用 `nsh_core::element::list`;行内不建 signal,行状态按 id 存在数据里。
- 立即需要的决定用 prop(`disabled`、`close_on_escape`),不用返回 bool 的回调。
- 平台差异:`main.rs` 用 `#[cfg(target_os = …)]` 选 `nsh_platform_*`;平台专属 UI 用 `nsh/mobile`、`nsh/desktop` 能力边界。
- 错误:引擎 `Error` 枚举 → `Failure { kind, message }` 跨传输;UI 把 `Failure` 转为可展示状态。
- 新 API 先查依赖源码(`cargo metadata --format-version 1` 找路径)或 `.nsh/types`,禁止凭其他框架类推。NSH 规则见 skill `nsh` 与 `nsh-design-guides`。
- 键盘与无障碍是硬性要求:每个操作可键盘完成,控件有 role/name。
- 不写 TODO、桩模块或"预留"空 crate;只落地真实、被使用、有测试的代码。
- 提交:Conventional Commits,主题用简体中文;scope 取 `app`/`ui`/`engine`/`imap`/`autoconfig`/`store`/`mcp`/`assets`/`omp`,纯文档用 `docs:`。

## Important Files

- `nsh.json`:`"rust": "."` + `"root": "App"`;`id` 为 `cn.fluxmail.app`(与 `src/main.rs` 的 `app_id` 保持一致)。
- `.github/workflows/release.yml`:手动触发的桌面端发布构建(`gh workflow run release.yml -f version=X.Y.Z -f release=true`),打包 macOS(arm64/x64,Developer ID 签名 + 公证 + staple 出 DMG)、Windows(x64/arm64,setup.exe + zip)和 Linux(x64/arm64,deb/rpm/tar.gz),可创建草稿 GitHub Release;macOS 证书与 App Store Connect API 密钥在仓库 Secrets。发版流程、AI 优化 Release Notes 与模板见 `.omp/skills/release/`(skill `release`)。
- `Cargo.toml`:workspace 根 + app crate;`[workspace.dependencies]` 统一版本;**`nsh-*` 版本必须与本机 `nsh` CLI 版本一致**(当前 0.11.0;`nsh update` 抬高依赖后若锁到新补丁版，用 `nsh upgrade` 同步 CLI)。引擎与 SQLite 依赖只在 `cfg(not(target_arch = "wasm32"))`。
- `src/lib.rs`:`#[native_module("fluxmail/native")]` 注册 `App`。
- `App.test.tsx`:从 TS 驱动 Rust 根的 headless 冒烟测试。

## Runtime/Tooling Preferences

- Rust 工具链 + `nsh` CLI + `cargo-nextest`。无 Node/npm;默认纯 Rust 模式。
- TSX 无 DOM、无 Node、无 npm UI 库。
- 推荐 Cargo 分支 huacnlee/cargo(跨项目共享构建缓存);不要在 `.cargo/config.toml` 设 `target-dir`/`rustflags`。
- 不要为适配本 app 修改 NSH 本身。

## Testing & QA

- 引擎与存储:`cargo nextest run -p fluxmail-engine -p fluxmail-store-sqlite -p fluxmail-imap -p fluxmail-autoconfig`;引擎单测用 `testing.rs` 的内存存储、假钥匙串与脚本化假 IMAP,IMAP crate 用本机回环上的脚本化假服务器(含自签 TLS),autoconfig 用假 fetcher,都不依赖真实邮箱或外网。找竞态用 `cargo nextest run -p fluxmail-engine --stress-count 30`。
- UI(Rust):`tests/*.rs` 用 `nsh_testing::Headless`,每个测试独立临时数据目录。
- UI(TS):`*.test.tsx` 用 `nsh/test`。
- 最后一次修改后验证受影响行为及调用方。跨 crate 交付或发布时跑 `cargo lint`、`cargo nt`、`nsh check`。虚拟列表覆盖行复用与屏外跳转。
- 改 `.omp/rules/` 后:`omp ttsr list` 确认被发现,`omp ttsr test --source tool --tool edit --path <目标文件> '<片段>'` 验证命中与放行。
- Headless 测试只证明行为;可见改动需在 light/dark 下目测(由用户执行,回复中注明"未做 GUI 验证")。

## 记忆(omp)

协议见 `.omp/RULES.md`，条目见 `.omp/memory/entries/<id>.md`。

@.omp/memory/INDEX.md
