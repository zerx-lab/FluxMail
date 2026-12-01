# Repository Guidelines

## Project Overview

FluxMail:全平台邮件客户端(PC: macOS/Windows/Linux;Android;Web),基于 NSH 0.7.2(Native Shell,Rust 模式)。
核心目标:**邮件引擎与 UI 解耦**。UI 只说协议(`fluxmail-proto` 的 Query/Command/Event),不认识引擎实现与传输。

当前状态:Cargo workspace 已分层;本地链路可用(账户增删,SQLite 持久化)。主窗口按状态切换:无账户时欢迎页(添加首个账户),有账户时 `ui::columns` 三栏邮件窗口(侧边栏邮箱 / 邮件列表 / 阅读栏,暂无邮件,显示占位;桌面是可拖宽并记住宽度的 `dock_area`,其他平台是 `split_view`);主窗口与设置窗口记住大小、位置与模式(`restore_bounds`);设置在桌面是独立窗口(`⌘,`),手机 / 平板叠在侧边栏上,含账户与外观标签。UI 基础:桌面自绘标题栏、主题分层(`theme.json` + `themes/` 强调色)、i18n(`locales/en.json`、`zh.json`)、窗口玻璃(macOS / Windows 11,只在侧边栏透出),存本机(见 `DESIGN.md` 第 5–7 节)。引擎已能收信:`ConfigureAccount` 登录校验后存设置与密码(系统钥匙串),每个已配置账户一个同步线程(IMAP 文件夹、最近 `sync_window` 封邮件头、标记双向同步、正文按需拉取并缓存),服务器设置走内置预设 + Mozilla autoconfig;UI 还未消费这些查询与事件(邮件 UI 是下一阶段),也尚无 SMTP 发信与 OAuth2。Web 与云端未实现,`wasm32` 构建会被 `src/backend` 的 `compile_error!` 明确拒绝。

## Architecture & Data Flow

```
UI 页面 (src/pages) ─▶ store (src/store,私有 signal) ─▶ dyn Backend (src/backend)
                                                         ├─ LocalBackend(原生):进程内 Arc<Engine>,调用经 nsh `blocking`
                                                         └─ 远程后端(未实现):WebSocket 传同一套 proto 枚举
Engine (crates/fluxmail-engine) ─┬▶ dyn Storage   ─▶ SqliteStorage (crates/fluxmail-store-sqlite)
                                 ├▶ dyn Secrets   ─▶ Keychain (src/backend/keychain.rs,系统钥匙串)
                                 ├▶ dyn Connector ─▶ ImapConnector (crates/fluxmail-imap)
                                 └▶ dyn Discovery ─▶ Autoconfig (crates/fluxmail-autoconfig)
每个已配置账户:同步线程(`crates/fluxmail-engine/src/worker.rs`)持有 IMAP 会话,定时 / 按 Sync 命令同步,同步间隙代引擎拉正文;服务器支持 IDLE 时另有 idle 线程(`crates/fluxmail-engine/src/idle.rs`)用第二个连接守着收件箱,来信即触发该邮箱同步
Engine::subscribe() ─▶ async_channel<Event> ─▶ store 在 nsh `spawn` 中应用事件
```

|crate / 目录|职责|依赖限制|
|---|---|---|
|`crates/fluxmail-proto`|ID、值类型(`EmailAddress` 校验)、`Query`/`Response`/`Command`/`Event`、`Failure`;serde 邻接标签 JSON 即线协议|只依赖 serde/thiserror;**必须能编译到 wasm32**|
|`crates/fluxmail-engine`|`Engine`:校验、执行命令、按应用顺序广播事件;同步线程与同步轮次(批量推本地标记 → 列文件夹 → 按 STATUS / LIST-STATUS 跳过没变的文件夹 → 增量拉邮件头 → 窗口内标记 / 删除对账,CONDSTORE 时只拉变化的标记);IDLE 线程;mail-parser 解析头与正文;`Storage`/`Secrets`/`Connector`/`Discovery` trait 与 `Services`、`EngineOptions`|**禁止**依赖 `nsh-*`;不需要编译到 wasm(只跑在原生 app 与未来的服务端);网络、密码、发现都经 trait,单测用 `testing.rs` 的假实现|
|`crates/fluxmail-store-sqlite`|`Storage` 的 SQLite 实现,经 SeaORM(`sea-orm-sync`,rusqlite 驱动;连接 `!Send`,跑在专属 `fluxmail-sqlite` 线程)。实体在 `src/entity/` 是代码侧的表结构;`migrate.rs` 的 `MIGRATIONS` 按 `PRAGMA user_version` 只增迁移,拒绝更新版本的库,迁移前 `quick_check` + `VACUUM INTO` 备份;debug 构建迁移后再跑 SeaORM schema sync(只增),release 只跑迁移;原始正文在 `message_bodies` 表|`rusqlite` 版本必须与 `sea-orm-sync` 所用一致(`libsqlite3-sys` 只能有一份),bundled|
|`crates/fluxmail-imap`|`Connector` 的 IMAP 实现:TLS / STARTTLS(rustls + ring + webpki-roots)、PLAIN/LOGIN、`ID`、modified UTF-7|`imap` 3.0.0-alpha.15;禁止 aws-lc-rs(移动端交叉编译)|
|`crates/fluxmail-autoconfig`|`Discovery` 实现:内置服务商预设 → `autoconfig.<域>` → `.well-known` → Thunderbird ISPDB|ureq(rustls/ring)+ roxmltree;只接受 SSL / STARTTLS 与密码认证|
|`src/backend/`|`Backend` trait(非 Send 的 boxed future + 事件 receiver);`local.rs` 仅原生,组装 `Services`;`keychain.rs` 是 `Secrets` 的系统钥匙串实现(各平台 keyring-core 存储)|唯一认识引擎实现的 app 层|
|`src/store/`|跨页共享状态唯一所有者;事件是修改列表的唯一路径(命令不做乐观更新)|只经 `Backend`|
|`src/ui/`|主题/动效 token、styled 控件|只用 `nsh_base` 行为 + `theme()`|
|`src/pages/`|屏幕|只用 `src/ui/` 控件,只经 store|

扩展点(新增时按此落位,不预建空壳):

- **Web**:新增远程 `Backend` 实现(nsh `fetch` + websocket,wasm32),替换 `src/backend` 的 `compile_error!`。macOS 的 `nsh-platform-macos` 缺 `net` feature,用 NSH 网络前先补上。
- **云端**:新增 `crates/fluxmail-server`,托管 `Engine` 并加认证、租户→账户授权、按在线会话调度同步;引擎本身不感知用户。服务端存储另起 `Storage` 实现(PostgreSQL 用本机共享实例 `pg`)。
- **协议增长**:先在 `fluxmail-proto` 加变体,再在 `Engine` 实现,最后 store/页面消费;每个 `Query` 对应同名 `Response` 变体。
- **Schema 变更**:先改 `src/entity/` 实体,再在 `MIGRATIONS` 末尾追加对应步骤,已发布步骤不改。debug 下 schema sync 会先把新表 / 新列加进开发库,但 release 只认迁移;`migrations_produce_the_entity_schema` 等测试在漏写迁移时失败。开发库被 sync 加过的列,之后迁移再加会冲突:删开发库重建。

## Key Directories

- `src/`:app crate(`nsh-app-fluxmail`,lib 名 `nsh_app_fluxmail`)。`lib.rs` UI 根 + native module,`main.rs` 桌面入口。
- `crates/`:工作区成员(见上表)。
- `tests/`:app 的 Rust headless UI 测试(`nsh_testing::Headless`)。
- `.omp/`:omp 的项目规则(`RULES.md`)、扩展(`extensions/`)与记忆(`memory/`),见下文"记忆"。
- `.config/nextest.toml`、`.cargo/config.toml`、`clippy.toml`:测试与 lint 配置。
- `.nsh/`(gitignore,生成物):runner 源码、打包产物、TSX 类型声明。勿手改。
- `assets/`:图标源文件与构建脚本。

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
cargo fmt
```

## Code Conventions & Common Patterns

- Rust edition 2024。组件 `#[component] pub fn PascalCase() -> impl IntoElement`;其余 snake_case。Rust `snake_case` 在 TSX 中为 `camelCase`。
- **安全基线(`[workspace.lints]`,每个 crate 写 `[lints] workspace = true`)**:`unsafe_code = forbid`;禁止 `unwrap`/`expect`/`panic!`/`todo!`/`unimplemented!`/`unreachable!`、下标与字符串切片(用 `get`)、有损 `as` 转换(用 `TryFrom`)、`print!`/`dbg!`(用 `log`);禁用 `std::thread::sleep`、`Instant::now`、`SystemTime::now`(注入时钟或用 `nsh_core::time`)。例外只能 `#[expect(lint, reason = "…")]`,禁止裸 `#[allow]`。
- 测试可 `unwrap`(`clippy.toml`)。集成测试文件(`tests/*.rs`)首行 `#![cfg(test)]`,否则非 `#[test]` 的辅助函数不享受该豁免。
- **组件只运行一次**:随状态更新的值传闭包或 signal。组件体里直接读 signal 得到的是快照。
- **单一状态所有者**:页面草稿是页面内 signal;跨页共享状态放 store(私有 signal + 公开方法)。
- **颜色只用主题 token**,禁止裸 hex/rgba;动效 token 与主题放一起。设计系统与每屏动效清单见 `DESIGN.md`。
- 页面只组合 `src/ui/` 中的控件;新外观先在 `ui` 加 variant。语义组件(Button、Menu、Dialog、Select、Sheet)不要用 `view()` 重造。
- 邮件列表等可增长集合用 `virtual_list`;行内不建 signal,行状态按 id 存在数据里。
- 立即需要的决定用 prop(`disabled`、`close_on_escape`),不用返回 bool 的回调。
- 平台差异:`main.rs` 用 `#[cfg(target_os = …)]` 选 `nsh_platform_*`;平台专属 UI 用 `nsh/mobile`、`nsh/desktop` 能力边界。
- 错误:引擎 `Error` 枚举 → `Failure { kind, message }` 跨传输;UI 把 `Failure` 转为可展示状态。
- 新 API 先查依赖源码(`cargo metadata --format-version 1` 找路径)或 `.nsh/types`,禁止凭其他框架类推。NSH 规则见 skill `nsh` 与 `nsh-design-guides`。
- 键盘与无障碍是硬性要求:每个操作可键盘完成,控件有 role/name。
- 不写 TODO、桩模块或"预留"空 crate;只落地真实、被使用、有测试的代码。

## Important Files

- `nsh.json`:`"rust": "."` + `"root": "App"`;`id` 仍为占位 `com.example.fluxmail`。
- `Cargo.toml`:workspace 根 + app crate;`[workspace.dependencies]` 统一版本;**`nsh-*` 版本必须与本机 `nsh` CLI 版本一致**(当前 0.7.2)。引擎与 SQLite 依赖只在 `cfg(not(target_arch = "wasm32"))`。
- `src/lib.rs`:`#[native_module("fluxmail/native")]` 注册 `App`。
- `crates/fluxmail-store-sqlite/src/migrate.rs`:`MIGRATIONS`(只增)与 `SchemaMode`;`src/entity/`:SeaORM 实体。
- `App.test.tsx`:从 TS 驱动 Rust 根的 headless 冒烟测试。

## Runtime/Tooling Preferences

- Rust 工具链 + `nsh` CLI + `cargo-nextest`。无 Node/npm;默认纯 Rust 模式。
- TSX 无 DOM、无 Node、无 npm UI 库。
- 推荐 Cargo 分支 huacnlee/cargo(跨项目共享构建缓存);不要在 `.cargo/config.toml` 设 `target-dir`/`rustflags`。
- 需要 PostgreSQL 时只用本机共享实例 `pg`(`localhost:5432`),禁止另起容器。
- 不要为适配本 app 修改 NSH 本身。

## Testing & QA

- 引擎与存储:`cargo nextest run -p fluxmail-engine -p fluxmail-store-sqlite -p fluxmail-imap -p fluxmail-autoconfig`;引擎单测用 `testing.rs` 的内存存储、假钥匙串与脚本化假 IMAP,IMAP crate 用本机回环上的脚本化假服务器(含自签 TLS),autoconfig 用假 fetcher,都不依赖真实邮箱或外网。找竞态用 `cargo nextest run -p fluxmail-engine --stress-count 30`。
- UI(Rust):`tests/*.rs` 用 `nsh_testing::Headless`,每个测试独立临时数据目录。
- UI(TS):`*.test.tsx` 用 `nsh/test`。
- 改完至少跑 `cargo lint` + `cargo nt` + `nsh check`。虚拟列表需覆盖行复用与屏外跳转。
- Headless 测试只证明行为;可见改动需在 light/dark 下目测(由用户执行,回复中注明"未做 GUI 验证")。

## 记忆(omp)

项目记忆在 `.omp/memory/`:`INDEX.md` 索引(下方自动导入),`entries/<id>.md` 详情。读写、更新、遗忘协议在 `.omp/RULES.md`(每次请求都携带,子代理也可见);`.omp/extensions/` 中的扩展在会话开始时报告过期/锚点变化的记忆,并在编辑锚定文件时提醒更新。**不要创建 `.omp/AGENTS.md`**:它会遮蔽本文件。

@.omp/memory/INDEX.md
