# Repository Guidelines

## Project Overview

FluxMail:全平台邮件客户端(PC: macOS/Windows/Linux;Android;Web),基于 NSH(Native Shell,Rust 模式)。
核心目标:**邮件引擎与 UI 解耦**,引擎是纯 Rust 逻辑,UI 只通过引擎公开 API 读写状态。

当前状态:`nsh init --template rust` 生成的模板,`src/lib.rs` 仍是计数器 demo;引擎、账户、协议、存储均未实现。不是 git 仓库。

## Architecture & Data Flow

现状:

```
src/main.rs ── platform::run_app(AppSource::Rust(Root::of::<nsh_app_fluxmail::App>()))  # 仅桌面 cargo run
nsh run / nsh package ── 读取 nsh.json {"rust": ".", "root": "App"} ── 挂载 App(所有 target,含 web/android)
src/lib.rs ── #[native_module("fluxmail/native")] 注册 App ── #[component] App → app_window().id("main")
```

目标分层(新增代码按此落位):

| 层 | 位置(约定) | 职责 | 依赖限制 |
|---|---|---|---|
| 引擎 | `crates/fluxmail-engine/`(工作区成员) | 账户、IMAP/SMTP(或 JMAP)、同步、本地缓存、MIME 解析、搜索 | **禁止**依赖 `nsh-*`;可单独 `cargo test` |
| 适配层 | `src/store/` | 把引擎事件转为 NSH signal / store;命令下发给引擎 | 唯一同时认识引擎与 NSH 的层 |
| UI 基础 | `src/ui/` | 主题 token、动效 token、styled 控件(Button、ListRow…) | 只用 `nsh_base` 行为 + `theme()` |
| 页面 | `src/pages/` 或按功能分目录 | 收件箱、阅读、撰写、账户设置 | 只从 `src/ui/` 取控件,只经 store 访问引擎 |

数据流:引擎(异步任务)→ 事件/快照 → store 私有 signal → UI 绑定闭包重跑;UI 操作 → store 命令 → 引擎。UI 不持有邮件数据副本,不直接做 I/O。

平台约束(设计引擎时必须考虑):

- Web 目标在浏览器内运行,**无法直连 IMAP/SMTP 的 TCP 端口**。引擎传输层须抽象(trait),Web 走 JMAP/HTTP 或 WebSocket 代理;方案待定。
- 引擎核心需能编译到 web 目标:网络、存储、计时器经 trait 注入,不要在核心里直接用 `std::net`、阻塞线程或文件系统。
- `Cargo.toml` 中 macOS 的 `nsh-platform-macos` **缺少 `net` feature**(Linux/Windows 有),需要 NSH 网络能力时先补上。

## Key Directories

- `src/`:app crate(`nsh-app-fluxmail`,lib 名 `nsh_app_fluxmail`)。`lib.rs` UI 根 + native module,`main.rs` 桌面入口。
- `.nsh/`(gitignore,生成物):`.nsh/rust/` runner 源码,`.nsh/out/` 默认打包产物,`.nsh/types/` TSX 类型声明,`.nsh/tsconfig.json`。勿手改。
- `target/`:Cargo 输出,遵循 `CARGO_TARGET_DIR`。
- 计划新增:`crates/fluxmail-engine/`、`src/ui/`、`src/store/`、`tests/`(Rust headless UI 测试)、`DESIGN.md`(设计系统与每屏动效清单)。

## Development Commands

```sh
nsh check                    # cargo check + 类型检查 App.test.tsx(工作中首选)
cargo check --all-targets    # 仅 Rust
nsh test                     # cargo test,再跑 *.test.tsx(headless)
nsh test nsh.json --trace    # 挂载内容与每次 commit 耗时
nsh run                      # 本机后端;--target android | web | macos | linux | windows | ios
nsh package --target web     # 或 android、macos、linux、windows、ios
cargo run                    # 直接跑桌面原生后端(GTK4 / AppKit / Win32)
cargo test -p fluxmail-engine  # 引擎单测(引擎 crate 建立后)
```

项目无 lint/format 脚本:使用 `cargo fmt`、`cargo clippy --all-targets`。

## Code Conventions & Common Patterns

- Rust edition 2024。组件 `#[component] pub fn PascalCase() -> impl IntoElement`;其余 snake_case。Rust `snake_case` 在 TSX 中为 `camelCase`。
- **组件只运行一次**:需要随状态更新的值必须传闭包或 signal,如 `text(move || format!("Count: {}", count.get()))`。组件体里直接读 signal 得到的是快照。
- **单一状态所有者**:页面草稿是页面内 signal;跨页面共享状态放 store(私有 signal + 公开方法)。
- **颜色只用主题 token**:`theme().background`、`theme().primary` 等;禁止裸 hex/rgba。缺的角色先加进主题。动效 token 与主题放一起。
- 页面只组合 `src/ui/` 中的控件;新外观先在 `ui` 加 variant。语义组件(Button、Menu、Dialog、Select、Sheet)不要用 `view()` 重造。
- 邮件列表、会话、搜索结果等可增长集合用 `virtual_list`;行内不建 signal,行状态按 id 存在数据里。
- 立即需要的决定用 prop(`disabled`、`close_on_escape`),不用返回 bool 的回调。
- 平台差异:`main.rs` 用 `#[cfg(target_os = …)]` 选 `nsh_platform_*`;平台专属 UI 用 `nsh/mobile`、`nsh/desktop` 能力边界,不散落 cfg。
- 引擎错误用自定义 `Error` 枚举 + `Result`;UI 层把错误转为可展示状态,不 `unwrap`。
- 新 API 先查依赖源码(`cargo metadata --format-version 1` 找路径)或 `.nsh/types`,禁止凭其他框架类推。NSH 规则详见 skill `nsh` 与 `nsh-design-guides`。
- 键盘与无障碍是硬性要求:每个操作可键盘完成,控件有 role/name。桌面与 Web 共用紧凑设计;Android 用 48dp 触控目标、sheet、返回键。

## Important Files

- `nsh.json`:app 元数据。`"rust": "."` + `"root": "App"` 表示 Rust 模式;`id` 仍为占位 `com.example.fluxmail`。
- `Cargo.toml`:独立 `[workspace]`;`nsh-core`/`nsh-base` 0.7.2;按 OS 选 `nsh-platform-*` 并显式列 feature。**`nsh-*` 版本必须与本机 `nsh` CLI 版本一致**,升级时一起改。
- `src/lib.rs`:`#[native_module("fluxmail/native")]` 是 TSX 可导入的导出集合;新增组件/模块用 `registry.register::<T>()` / `registry.module::<T>()` / `registry.class::<T>()`。
- `src/main.rs`:桌面入口,窗口 480×640,非桌面 OS `compile_error!`。
- `App.test.tsx`:从 TS 驱动 Rust 根的 headless 测试。
- `tsconfig.json`:继承 `.nsh/tsconfig.json`(由 `nsh check`/`nsh build` 生成)。

## Runtime/Tooling Preferences

- Rust 工具链 + `nsh` CLI(`nsh --version` 确认)。无 Node/npm;TSX 只在需要热更新屏幕时加(`App.tsx` + `nsh run App.tsx`,跑在 QuickJS)。默认保持纯 Rust 模式。
- TSX 无 DOM、无 Node、无 npm UI 库;标准模块仅 `buffer`、`console`、`crypto`、`fs/promises`、`net`、`os`、`path`、`process`、`url`、`websocket`、`zlib`。
- 推荐 Cargo 分支 huacnlee/cargo(跨项目共享构建缓存),非必需。
- 需要 PostgreSQL(如服务端代理/测试)时只用本机共享实例 `pg`(`localhost:5432`),禁止另起容器;客户端本地缓存优先嵌入式存储。
- 不要为适配本 app 修改 NSH 本身。

## Testing & QA

- 引擎:纯 Rust 单测/集成测试,`cargo test -p fluxmail-engine`;协议层用假传输(trait 实现)测试,不依赖真实邮箱。
- UI(Rust):`tests/*.rs` 用 `nsh_testing::Headless`(需加 dev-dependencies,见 nsh skill `references/rust-testing.md`):
  ```rust
  let mut app = Headless::start(EngineConfig::new(Root::of::<nsh_app_fluxmail::App>())).unwrap();
  app.wait_for("Inbox").unwrap();
  app.press("Compose").unwrap();
  ```
- UI(TS):`*.test.tsx` 用 `nsh/test` 的 `open(".")`、`app.texts()`、`app.press(...)`。
- 改完至少跑 `nsh check` + `nsh test`。虚拟列表需覆盖行复用与屏外跳转。
- 当前仅 `App.test.tsx`(计数器),替换 demo 时同步改写;无 CI、无覆盖率要求。
- Headless 测试只证明行为;可见改动需在 light/dark 下目测(由用户执行时在回复中注明"未做 GUI 验证")。
