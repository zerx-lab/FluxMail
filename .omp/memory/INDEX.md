# 项目记忆索引

行格式:`- [<id>](entries/<id>.md) · <kind> · <summary>`;kind 取 decision|constraint|gotcha|preference|fact。协议见 `.omp/RULES.md`。

- [headless-selectors](entries/headless-selectors.md) · gotcha · Headless 选择器:滑杆角色是 adjustable;nav_page 页头动作在应用页头与系统页头各一份需 nth=0;窗口属性要按窗口节点合并 OpenWindow 与 SetAttributes 命令
- [headless-ios-split-view](entries/headless-ios-split-view.md) · gotcha · Headless 默认 Os 是 iOS,split_view 在 iOS 是系统 UISplitViewController、Headless 不布局(按钮报 covered);手机分栏测试设 Os::Android
- [android-package-env](entries/android-package-env.md) · gotcha · 本机 Android 默认打包缺 armv7-linux-androideabi target。arm64 编译需按 NDK 完整版本核对 clang 路径
- [split-view-no-widths](entries/split-view-no-widths.md) · gotcha · nsh_base 0.7.2 的 split_view 不暴露列宽 prop/事件,宽度无法记住;桌面三栏改用受控 dock_area(ui::columns),窗口位置用 window().restore_bounds(true)
- [nav-page-opaque-backdrop](entries/nav-page-opaque-backdrop.md) · gotcha · NSH 0.7.2 起(0.8.0 仍在)在 macOS/Windows 给每个 nav_page(ViewKind::Screen)垫一层窗口色不透明底,会盖住窗口玻璃;桌面主窗口表面不要用 nav_stack/nav_page
- [netease-imap-id](entries/netease-imap-id.md) · gotcha · 网易 163/126/yeah 登录后不发 IMAP ID 命令就拒绝 SELECT(Unsafe Login);fluxmail-imap 在服务器声明 ID 时登录后立即发送
- [imap-wire-gotchas](entries/imap-wire-gotchas.md) · gotcha · fluxmail-imap 是自写协议层(不再用 imap crate);COMPRESS 启用时 OK 之后已缓冲字节须交给解压层;非 ASCII 的 LOGIN 凭据必须用 literal;STORE 先清后设,UNCHANGEDSINCE 拒绝见 [MODIFIED];UNKNOWN-CTE 后整段回退不得再用 BINARY;SAVE PARTIAL 不能带 COUNT;OBJECTID 下复制与移动同 EMAILID
- [engine-workers-start-early](entries/engine-workers-start-early.md) · gotcha · Engine::new 返回前已为配置好的账户启动同步线程。当前 store 先订阅再读 Accounts；邮件消费者也须在订阅后读取 SyncStates 和 Mailboxes 快照
- [seaorm-sync-storage](entries/seaorm-sync-storage.md) · decision · 存储选 sea-orm-sync 而非 async sea-orm(Storage 同步、跑在引擎线程);坑:连接 !Send、读不了 u64、STRICT 表 u16/bool 需显式 column_type、schema sync 不发现类型漂移
- [engine-test-barriers](entries/engine-test-barriers.md) · gotcha · PushFlags 通常不发 Idle；发件箱到期会触发完整同步。发件测试等目标条目的结果事件，IMAP 正文请求用暂停点作屏障
- [fts-trigram-search](entries/fts-trigram-search.md) · gotcha · message_search 是 FTS5 trigram 虚拟表:<3 字符查询返回空,存储层改走转义 % _ \ 的 LIKE;SeaORM schema sync 不认识虚拟表,只能手写迁移并在实体一致性测试中排除
- [oauth-provider-quirks](entries/oauth-provider-quirks.md) · fact · OAuth 服务商怪癖:Entra 拒绝 [::1] 回调(重定向主机保持 localhost);设备码只给 Microsoft(Google 禁 Gmail 范围);Fastmail 令牌端点是 /oauth/refresh;Yandex 回调须精确匹配含端口,只能吊销设备令牌
- [doh-resolver-limits](entries/doh-resolver-limits.md) · fact · DoH JSON 接口差异:doh.pub 不支持 SRV 查询(400),不能作默认解析器;Google/AliDNS 用 /resolve,Cloudflare 用 /dns-query;发现阶段顺序中 Microsoft v2 必须最后(会发送完整地址)
- [ovnfs-apply-gaps](entries/ovnfs-apply-gaps.md) · gotcha · ovnfs apply 合并子代理 checkout 时可能漏掉重新生成的测试夹具(crypto smime 的 .key/.pem/.p12),解决冲突后不要再跑 apply(会把主区已改动重新标成冲突);合并后对 checkout 改过的目录 diff -rq 核对
- [server-api-quirks](entries/server-api-quirks.md) · fact · Graph messageRule PATCH 整体替换 conditions/actions,无旗标动作，定时自动回复须起止俱全;Gmail 过滤器无 update、转发需已验证地址;JMAP 状态随计数变化、延迟发送靠 HOLDFOR 而非 holdUntil;SMTP FUTURERELEASE 不可撤回
- [carddav-single-host](entries/carddav-single-host.md) · decision · fluxmail-carddav 只把凭据发往账户配置 URL 的主机,重定向或 href 指向其他主机即报 Protocol 错误;iCloud 这类跨主机服务商因此不可用,放宽前先设计按主机授权
- [cargo-shared-target-lock](entries/cargo-shared-target-lock.md) · gotcha · 本机 huacnlee cargo 忽略 CARGO_TARGET_DIR/build-dir,所有检出共用 ~/.cargo/targets 并按单元 flock;多个子代理同时冷编译(如 rustup 更新后)会互锁挂死,需杀掉卡住的 cargo 后串行构建
