---
id: nsh-dynamic-spawn-cancelled
kind: gotcha
summary: NSH 的 dynamic 重建取消旧 Owner 的 spawn，仅复用静态同类节点；Owner 先销毁子节点再 cleanup；按键给最新绑定；Renderer 相同 key 和值跨挂载共享上下文
anchors: [src/pages/mail_reader.rs, src/ui/reader.rs, src/ui/attachment_viewer.rs, src/pages/settings/rules.rs, src/pages/compose.rs, src/pages/settings.rs, src/pages/command_keys.rs, src/extensions.rs, src/extensions/attachments/tests.rs]
verified: 2026-12-23
---

- **结论**: 在 `dynamic(...)` 子树内的按钮/回调里，若写入会触发该 `dynamic` 重建的 signal，随后(或之前)直接 `spawn(...)`，`spawn` 绑定的 `Owner::current()` 会被同步 dispose，任务在开始前就被 `handle.cancel()` 静默取消。
- **原因**: NSH `Owner::scope` 执行监听器时不 batch，写入 signal 立即驱动 `render_effect` 重建 `dynamic` 并销毁旧 `Owner`；`spawn` 注册的 `removable_cleanup(|| handle.cancel())` 挂在已销毁 `Owner` 上时会当场执行取消。
- **如何应用**:
  1. 在稳定父作用域捕获 `let owner = Owner::current();`（如 `selected_message` 的 `message_owner`），异步任务统一通过 `owner.run(|| { spawn(async move { ... }); })` 派生。
  2. 仅控制显隐的浮层/弹窗用 `when(move || sig.with(Option::is_some), ...)` 而非 `dynamic`，避免 `Some -> Some` 更新整块重建。
  3. Owner 更换不保证原生节点更换:外层区域重建时，其静态子树中未加 key 的节点按类型、按顺序复用;嵌套 `dynamic`/`when` 区域(`bind_region`)每次都新建节点。阅读栏故意不加 key,正文 WebView 放在 `message_content` 区域之外(`message_web`),切信只换 HTML 源，省掉新建 WKWebView(数据存储、进程、数帧与 `LOAD_WAIT`)。复用的 WebView 只认创建时的 `url_scheme` 与 `incognito`,cid 请求经 `CidRoute` 转给当前邮件;相同 HTML 靠文末邮件 ID 注释保证换源。滚动复位在 `after_render` 里 `scroll_to`(构建时 ref 未绑定;挂载后再调会残留 8pt),见 `tests/threads_batch.rs` 的 `old_sender_mail_keeps_inbox_order_and_starts_at_the_top` 与 `tests/mail_engine.rs` 的 `reopened_html_loads_into_the_previous_messages_web_view`。
- **销毁顺序**: `clean_node` 先按创建逆序销毁 Owner 拥有的子节点(含其中建的 signal),再跑该 Owner 的 `cleanup`。外层 `cleanup` 读内层 signal 只得到 `None`。要在拆除时取内层状态，在状态之后新建一个 effect 并在其中注册 `cleanup`(见 `compose.rs` 的 `keep_work_on_teardown`)。
- **按键**: `on_key` 绑定由最新挂载者接收，处理函数什么都不做也会吞键。只在可用时挂绑定(`when(...)` 包住，见 `settings.rs` 的 `over_pages`、`command_keys.rs` 跳过桌面专属命令)。
- **Renderer**: NSH 0.10.1 `element/renderer.rs` 的 RustFn 按 key 缓存内容和 Owner，相同值跨位置复用。多个挂载要读不同上下文时，用稳定且每次挂载唯一的 key，不能只按注册编号；否则两个中心会同时操作同一账户，选择器也会继承工具栏能力。见 `mounted_contributions_follow_only_their_center_and_expire_on_removal`。
- **证据**: `nsh-core-0.9.0`/`0.10.1` `element/ambient.rs` (`spawn`) 与 `element/reactive.rs` (`Owner::scope`、`removable_cleanup`)；`src/pages/mail_reader.rs` `open_preview` 切换附件卡死在 `Loading` 的修复与 `tests/mail_engine.rs` 回归测试；邮件规则「重新加载」卡死的修复(`EditorScope::spawn`)与 `tests/rules.rs` `reload_shows_rules_and_reply_saved_elsewhere`。
