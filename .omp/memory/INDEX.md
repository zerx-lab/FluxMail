# 项目记忆索引

行格式:`- [<id>](entries/<id>.md) · <kind> · <summary>`;kind 取 decision|constraint|gotcha|preference|fact。协议见 `.omp/RULES.md`。

- [headless-selectors](entries/headless-selectors.md) · gotcha · Headless 选择器:滑杆角色是 adjustable;nav_page 页头动作在应用页头与系统页头各一份需 nth=0;Screen::shows 只认文字、选择器用 matches;窗口属性要按窗口节点合并 OpenWindow 与 SetAttributes 命令
- [headless-ios-split-view](entries/headless-ios-split-view.md) · gotcha · Headless 默认 Os 是 iOS,split_view 在 iOS 是系统 UISplitViewController、Headless 不布局(按钮报 covered);手机分栏测试设 Os::Android
- [android-package-env](entries/android-package-env.md) · gotcha · 本机 Android 默认打包缺 armv7-linux-androideabi target。arm64 编译需按 NDK 完整版本核对 clang 路径
- [split-view-no-widths](entries/split-view-no-widths.md) · gotcha · NSH 0.8.0 的 split_view 无列宽 prop；桌面用受控 dock_area 恢复列宽，用 window().restore_bounds(true) 恢复窗口位置
- [nav-page-opaque-backdrop](entries/nav-page-opaque-backdrop.md) · gotcha · NSH 0.7.2 起(0.9.0 仍在)在 macOS/Windows 给每个 nav_page(ViewKind::Screen)垫一层窗口色不透明底,会盖住窗口玻璃;桌面主窗口表面不要用 nav_stack/nav_page
- [netease-imap-id](entries/netease-imap-id.md) · gotcha · 网易 163/126/yeah 登录后不发 IMAP ID 命令就拒绝 SELECT(Unsafe Login);fluxmail-imap 在服务器声明 ID 时登录后立即发送
- [imap-wire-gotchas](entries/imap-wire-gotchas.md) · gotcha · fluxmail-imap 是自写协议层(不再用 imap crate);COMPRESS 启用时 OK 之后已缓冲字节须交给解压层;非 ASCII 的 LOGIN 凭据必须用 literal;STORE 先清后设,UNCHANGEDSINCE 拒绝见 [MODIFIED];UNKNOWN-CTE 后整段回退不得再用 BINARY;SAVE PARTIAL 不能带 COUNT;OBJECTID 下复制与移动同 EMAILID
- [engine-workers-start-early](entries/engine-workers-start-early.md) · gotcha · Engine::new 返回前已启动已配置账户的同步线程。Store 先订阅，再取 Accounts、Mailboxes、SyncStates 和 Outbox 快照，随后消费事件
- [seaorm-sync-storage](entries/seaorm-sync-storage.md) · decision · 存储选 sea-orm-sync 而非 async sea-orm(Storage 同步、跑在引擎线程);坑:连接 !Send、读不了 u64、STRICT 表 u16/bool 需显式 column_type、schema sync 不发现类型漂移
- [engine-test-barriers](entries/engine-test-barriers.md) · gotcha · PushFlags 通常不发 Idle；限流等待期间发件箱到期可独立处理。发件测试等目标条目的结果事件，IMAP 正文请求用暂停点作屏障
- [fts-trigram-search](entries/fts-trigram-search.md) · gotcha · message_search 是 FTS5 trigram 虚拟表:<3 字符查询走转义 % _ \ 的 LIKE;加列只能重建表(重建删除触发器);文本条件须用 {subject sender recipients body} 列过滤;SeaORM 不认识虚拟表,只能手写迁移
- [oauth-provider-quirks](entries/oauth-provider-quirks.md) · fact · OAuth 服务商怪癖:Entra 拒绝 [::1] 回调(重定向主机保持 localhost);设备码只给 Microsoft(Google 禁 Gmail 范围);Fastmail 令牌端点是 /oauth/refresh;Yandex 回调须精确匹配含端口,只能吊销设备令牌
- [doh-resolver-limits](entries/doh-resolver-limits.md) · fact · DoH JSON 接口差异:doh.pub 不支持 SRV 查询(400),不能作默认解析器;Google/AliDNS 用 /resolve,Cloudflare 用 /dns-query;发现阶段顺序中 Microsoft v2 必须最后(会发送完整地址)
- [ovnfs-apply-gaps](entries/ovnfs-apply-gaps.md) · gotcha · ovnfs apply / 任务自动合并可能漏掉子代理新增或重新生成的非 .rs 文件(smime .key/.pem/.p12、oauth testdata/*.pem),解决冲突后不要再跑 apply;合并后对 checkout 改过的目录 diff -rq 核对
- [server-api-quirks](entries/server-api-quirks.md) · fact · Graph messageRule PATCH 整体替换 conditions/actions,无旗标动作，定时自动回复须起止俱全;Gmail 过滤器无 update、转发需已验证地址;JMAP 状态随计数变化、延迟发送靠 HOLDFOR 而非 holdUntil;SMTP FUTURERELEASE 不可撤回
- [carddav-single-host](entries/carddav-single-host.md) · decision · fluxmail-carddav 只把凭据发往账户配置 URL 的主机,重定向或 href 指向其他主机即报 Protocol 错误;iCloud 这类跨主机服务商因此不可用,放宽前先设计按主机授权
- [cargo-shared-target-lock](entries/cargo-shared-target-lock.md) · gotcha · 本机 huacnlee cargo 忽略 CARGO_TARGET_DIR/build-dir,所有检出共用 ~/.cargo/targets 并按单元 flock;多个子代理同时冷编译(如 rustup 更新后)会互锁挂死,需杀掉卡住的 cargo 后串行构建
- [mail-parser-charset-gaps](entries/mail-parser-charset-gaps.md) · gotcha · mail-parser(full_encoding)把 ISO-2022-KR 与 HZ-GB-2312 整段替换为占位符,引擎在 parse/charsets.rs 自行解码;新增字符集问题先查这里
- [pgp-crate-quirks](entries/pgp-crate-quirks.md) · gotcha · pgp 0.21.1:锁定私钥签名只报 invalid input(先查 is_encrypted 返回 PassphraseRequired);v6 有效期在直接密钥签名里;secret::export 忽略 public 参数，吊销/续期后用 Crypto::update_secret 同步
- [carddav-ntlm-connection](entries/carddav-ntlm-connection.md) · decision · CardDAV 的 HTTP NTLM 每个请求在同一连接上走完三步握手,依赖 agent 每主机只留一条空闲连接加交换锁;服务器在 NTLM 质询里回 Connection: close 即报 Protocol 错误
- [wks-protocol-facts](entries/wks-protocol-facts.md) · fact · WKS 确认请求外层 multipart/signed,内层 application/vnd.gnupg.wks 部分是 ASCII 装甲的加密消息;keyserver 找到的提供方密钥签名状态为 Unverified,引擎接受 Valid/Unverified 但要求签名指纹等于该密钥
- [arrival-hooks-per-round](entries/arrival-hooks-per-round.md) · decision · 新邮件到达类钩子(回复提醒取消、IMAP 正文预取)挂在 worker 每轮同步末按轮运行,不挂某个驱动的 store_items;定时任务(snooze、回复提醒到期、保留策略)共用 snooze::round 计时线程
- [jscontact-vcard-bridge](entries/jscontact-vcard-bridge.md) · gotcha · JMAP 联系人经 vCard 桥接:VCard::new 只有全名时会猜 N 拆分,回写 JSContact 须区分猜测与真实编辑;ContactCard state 整账户共享,增量要按 addressBookIds 自行过滤
- [people-api-quirks](entries/people-api-quirks.md) · fact · Google People API:syncToken 约 7 天过期回 400 EXPIRED_SYNC_TOKEN(或 410)须全量重拉且绑定首次 personFields;updateContact etag 冲突是 400 FAILED_PRECONDITION 非 412;contactGroups.list 不带成员需 batchGet+maxMembers;缺 contacts 作用域回 403 ACCESS_TOKEN_SCOPE_INSUFFICIENT
- [graph-contacts-facts](entries/graph-contacts-facts.md) · fact · Graph 联系人:v1.0 GET contactFolders 不列默认文件夹(用 contactFolders/contacts 或 /me/contacts 的 parentFolderId);delta 只有按文件夹;无 UID 查找(丢应答重试会建出重复卡)、无分组、无删除照片接口
- [nsh-part-state-styles](entries/nsh-part-state-styles.md) · gotcha · NSH 0.9.0 组件部件样式(item_style 等 TextPartStyle/StyleRefinement)没有 focus:/hover: 变体方法,状态样式只能走 *_class 主题类(如 focus:bg-accent);View::expanded_style 收 Style 值不收闭包
- [qq-imap-quirks](entries/qq-imap-quirks.md) · fact · QQ 邮箱 XMIMAP4Server 登录后声明 IDLE 但实测不实时推送 EXISTS(SMTP 与 APPEND 到达后 20s 内及 DONE 均无推送),且新邮件到达后 SELECT 的 UIDNEXT 可能滞后小于实际新邮件 UID;无 CONDSTORE/UNSELECT
- [modular-hot-ui-architecture](entries/modular-hot-ui-architecture.md) · preference · UI 模块化与热更新扩展架构:核心引擎协议之外每个页面与业务块都是只经上下文取状态的低耦合独立组件,经 Extensions 注册表与 fluxmail/native 导出支持 TSX/.nshpkg 热更新、插槽注入与面板替换
- [nsh-bound-overrides-static-style](entries/nsh-bound-overrides-static-style.md) · gotcha · NSH StyleRefinement::resolved 先应用静态属性再执行响应式闭包,因此后调用静态 .rounded_full() 无法覆盖先前的 .rounded(fn);需圆形的按钮不能先绑定响应式圆角
- [nsh-rn-layout-defaults](entries/nsh-rn-layout-defaults.md) · gotcha · NSH 布局默认值是 React Native 的(flex_shrink 0、最小尺寸 0、列方向):flex 子项空间不足时不会自动收缩,须显式 .flex_shrink(1.0) 或 .flex_1();只写 min_w(0)+overflow_hidden 只会被裁切
- [nsh-overlay-cancel-steals-escape](entries/nsh-overlay-cancel-steals-escape.md) · gotcha · NSH overlay 一旦监听 on_cancel,核心就注册最高优先级的 Escape 绑定(When::Always),抢在命令面板、对话框、搜索框之前吃掉第一次 Escape;不持焦点的浮层(错误通知)不要监听 on_cancel
- [visual-harness-macos](entries/visual-harness-macos.md) · fact · 目视检查用 nsh test <x>.test.tsx --target macos:app.screenshot(path) 在真实 AppKit 出 PNG(headless 不出图),app.layout(selector) 量尺寸;默认后台窗口不抢焦点,--foreground 才成为活动应用;种子数据靠 TSX 入口把 sqlite 写进 process.dataDir 再挂 <App ephemeral />;open 的 width/height 在 macOS 不生效(窗口先开 480×360),open 后须立刻 setViewport;本机真实点击会以 PressOutside 随机关掉已打开的菜单
- [visual-harness-ios-sim](entries/visual-harness-ios-sim.md) · fact · 手机布局目视检查用 nsh test <x>.test.tsx --target ios:在 iOS 模拟器上跑真实 UIKit 并 app.screenshot 出 PNG;需 rustup target aarch64-apple-ios-sim(首次宿主构建约 3 分钟);模拟器能读宿主 /tmp 种子库;open 不可传 width/height;菜单是贴底 sheet,靠选项或 Escape 关闭
- [nsh-webview-blob-and-tree-gotchas](entries/nsh-webview-blob-and-tree-gotchas.md) · gotcha · NSH 0.9.0 WebView 拒绝 blob:null 与非 http/https 主帧 base_url(PDF 须用 base_url=None + 静态 iframe 走自定义 url_scheme,零 JS);nsh_base::Tree 在 GUI 下不传 render_item 只画裸文本(无缩进无箭头)且内置滚动不可外包 scroll
- [nsh-dynamic-spawn-cancelled](entries/nsh-dynamic-spawn-cancelled.md) · gotcha · NSH 事件回调在控件所属 Owner::scope 下同步通知信号;dynamic 内按钮若先写回触发该 dynamic 重建的信号再 spawn,旧 Owner 立即 dispose 并当场 cancel 新任务,须用长生命周期 Owner::run(|| spawn(...)) 且条件显隐改用 when
