# 项目记忆索引

协议见 `.omp/RULES.md`。记忆只是线索:用之前对照代码核实,冲突时以代码/用户为准并立即修正记忆。
行格式:`- [<id>](entries/<id>.md) · <kind> · <summary>`;kind 取 decision|constraint|gotcha|preference|fact;上限 40 条,一条一事。
需要细节时读 `.omp/memory/entries/<id>.md`。

- [no-omp-agents-md](entries/no-omp-agents-md.md) · gotcha · 不要创建 .omp/AGENTS.md:它与根 AGENTS.md 同深度,native 优先级更高,会把根 AGENTS.md 整个顶掉
- [web-engine-boundary](entries/web-engine-boundary.md) · decision · 引擎永不编译到 wasm;Web = wasm UI + 经 fluxmail-proto 协议连远程后端,多租户只存在于未来的服务端 crate
- [no-placeholders](entries/no-placeholders.md) · preference · 用户拒绝 TODO、占位模块和「预留」crate;只写真实、被使用、有测试的代码
- [macos-net-feature](entries/macos-net-feature.md) · gotcha · 根 Cargo.toml 里 nsh-platform-macos 缺 net feature(linux/windows 有);用 NSH 网络能力前先补上
- [clippy-test-allowances](entries/clippy-test-allowances.md) · gotcha · clippy.toml 的测试豁免只覆盖 #[test] 函数与 #[cfg(test)] 项;集成测试文件需首行 #![cfg(test)],否则辅助函数里的 unwrap 被 deny
- [headless-selectors](entries/headless-selectors.md) · gotcha · Headless 选择器:滑杆角色是 adjustable;nav_page 页头动作在应用页头与系统页头各一份需 nth=0;窗口属性要按窗口节点合并 OpenWindow 与 SetAttributes 命令
- [headless-ios-split-view](entries/headless-ios-split-view.md) · gotcha · Headless 默认 Os 是 iOS,split_view 在 iOS 是系统 UISplitViewController、Headless 不布局(按钮报 covered);手机分栏测试设 Os::Android
- [android-package-env](entries/android-package-env.md) · gotcha · 本机 nsh package --target android 跑不通:缺 armv7-linux-androideabi target,NDK 30 缺 darwin-x86_64 的 aarch64-linux-android26-clang;ring 交叉检查需 CC_aarch64_linux_android 指向 NDK 28 clang
- [split-view-no-widths](entries/split-view-no-widths.md) · gotcha · nsh_base 0.7.2 的 split_view 不暴露列宽 prop/事件,宽度无法记住;桌面三栏改用受控 dock_area(ui::columns),窗口位置用 window().restore_bounds(true)
- [nav-page-opaque-backdrop](entries/nav-page-opaque-backdrop.md) · gotcha · NSH 0.7.2 在 macOS/Windows 给每个 nav_page(ViewKind::Screen)垫一层窗口色不透明底,会盖住窗口玻璃;桌面主窗口表面不要用 nav_stack/nav_page
- [netease-imap-id](entries/netease-imap-id.md) · gotcha · 网易 163/126/yeah 登录后不发 IMAP ID 命令就拒绝 SELECT(Unsafe Login);fluxmail-imap 在服务器声明 ID 时登录后立即发送
- [imap-crate-quirks](entries/imap-crate-quirks.md) · gotcha · imap 3.0.0-alpha.15 遇畸形应答会 panic(catch_unwind 转 Unreachable);不能登录前 STARTTLS;IDLE 失败后 Handle::drop 会阻塞,失败一律当 Unreachable;imap-proto 引号名保留转义需 unquote
- [engine-workers-start-early](entries/engine-workers-start-early.md) · gotcha · Engine::new 立即为已配置账户启动同步线程,早于任何 subscribe;消费方须先 subscribe 再查 SyncStates/Mailboxes 快照,否则漏掉首轮事件
- [seaorm-sync-storage](entries/seaorm-sync-storage.md) · decision · 存储用 sea-orm-sync(非 async sea-orm):debug 迁移后跑 schema sync,release 只跑只增 MIGRATIONS;连接 !Send 需专属线程;rusqlite 版本跟随它;不能读 u64;STRICT 表实体需显式 column_type
- [engine-test-barriers](entries/engine-test-barriers.md) · gotcha · 引擎测试:SetFlags 只发 PushFlags,不产生 Syncing/Idle 事件,等 Idle 会挂住;用 FakeServer 的 Call 日志观察,以 Sync+等 Idle 作屏障;正文请求只在邮箱边界被服务
