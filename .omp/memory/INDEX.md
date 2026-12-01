# 项目记忆索引

行格式:`- [<id>](entries/<id>.md) · <kind> · <summary>`;kind 取 decision|constraint|gotcha|preference|fact。协议见 `.omp/RULES.md`。

- [headless-selectors](entries/headless-selectors.md) · gotcha · Headless 选择器:滑杆角色是 adjustable;nav_page 页头动作在应用页头与系统页头各一份需 nth=0;窗口属性要按窗口节点合并 OpenWindow 与 SetAttributes 命令
- [headless-ios-split-view](entries/headless-ios-split-view.md) · gotcha · Headless 默认 Os 是 iOS,split_view 在 iOS 是系统 UISplitViewController、Headless 不布局(按钮报 covered);手机分栏测试设 Os::Android
- [android-package-env](entries/android-package-env.md) · gotcha · 本机 nsh package --target android 跑不通:缺 armv7-linux-androideabi target,NDK 30 缺 darwin-x86_64 的 aarch64-linux-android26-clang;ring 交叉检查需 CC_aarch64_linux_android 指向 NDK 28 clang
- [split-view-no-widths](entries/split-view-no-widths.md) · gotcha · nsh_base 0.7.2 的 split_view 不暴露列宽 prop/事件,宽度无法记住;桌面三栏改用受控 dock_area(ui::columns),窗口位置用 window().restore_bounds(true)
- [nav-page-opaque-backdrop](entries/nav-page-opaque-backdrop.md) · gotcha · NSH 0.7.2 在 macOS/Windows 给每个 nav_page(ViewKind::Screen)垫一层窗口色不透明底,会盖住窗口玻璃;桌面主窗口表面不要用 nav_stack/nav_page
- [netease-imap-id](entries/netease-imap-id.md) · gotcha · 网易 163/126/yeah 登录后不发 IMAP ID 命令就拒绝 SELECT(Unsafe Login);fluxmail-imap 在服务器声明 ID 时登录后立即发送
- [imap-wire-gotchas](entries/imap-wire-gotchas.md) · gotcha · fluxmail-imap 是自写协议层(不再用 imap crate);COMPRESS 启用时 OK 之后已缓冲字节须交给解压层;非 ASCII 的 LOGIN 凭据必须用 literal;STORE 先清后设,UNCHANGEDSINCE 拒绝见 [MODIFIED]
- [engine-workers-start-early](entries/engine-workers-start-early.md) · gotcha · Engine::new 立即为已配置账户启动同步线程,早于任何 subscribe;消费方须先 subscribe 再查 SyncStates/Mailboxes 快照,否则漏掉首轮事件
- [seaorm-sync-storage](entries/seaorm-sync-storage.md) · decision · 存储选 sea-orm-sync 而非 async sea-orm(Storage 同步、跑在引擎线程);坑:连接 !Send、读不了 u64、STRICT 表 u16 需显式 column_type、schema sync 不发现类型漂移
- [engine-test-barriers](entries/engine-test-barriers.md) · gotcha · 引擎测试:SetFlags 只发 PushFlags,不产生 Syncing/Idle 事件,等 Idle 会挂住;用 FakeServer 的 Call 日志观察,以 Sync+等 Idle 作屏障;正文请求只在邮箱边界被服务
- [fts-trigram-search](entries/fts-trigram-search.md) · gotcha · message_search 是 FTS5 trigram 虚拟表:<3 字符查询返回空,存储层改走转义 % _ \ 的 LIKE;SeaORM schema sync 不认识虚拟表,只能手写迁移并在实体一致性测试中排除
