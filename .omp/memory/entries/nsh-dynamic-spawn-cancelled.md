---
id: nsh-dynamic-spawn-cancelled
kind: gotcha
summary: NSH 0.9.0 中 dynamic 重建会取消旧 Owner 下的 spawn，却可能复用原生滚动视图；跨重建任务用稳定父 Owner，独立文档用 key
anchors: [src/pages/mail_reader.rs, src/ui/attachment_viewer.rs]
verified: 2026-12-14
---

- **结论**: 在 `dynamic(...)` 子树内的按钮/回调里，若写入会触发该 `dynamic` 重建的 signal，随后(或之前)直接 `spawn(...)`，`spawn` 绑定的 `Owner::current()` 会被同步 dispose，任务在开始前就被 `handle.cancel()` 静默取消。
- **原因**: NSH `Owner::scope` 执行监听器时不 batch，写入 signal 立即驱动 `render_effect` 重建 `dynamic` 并销毁旧 `Owner`；`spawn` 注册的 `removable_cleanup(|| handle.cancel())` 挂在已销毁 `Owner` 上时会当场执行取消。
- **如何应用**:
  1. 在稳定父作用域捕获 `let owner = Owner::current();`（如 `selected_message` 的 `message_owner`），异步任务统一通过 `owner.run(|| { spawn(async move { ... }); })` 派生。
  2. 仅控制显隐的浮层/弹窗用 `when(move || sig.with(Option::is_some), ...)` 而非 `dynamic`，避免 `Some -> Some` 更新整块重建。
  3. Owner 更换不保证原生节点更换。Headless 中滚动后切信复用同一 Scroll 节点，挂载时 `scroll_to` 仍残留 8pt 偏移。阅读内容按邮件 ID 设置 `.key(...)` 后顶距稳定，见 `tests/threads_batch.rs` 的 `old_sender_mail_keeps_inbox_order_and_starts_at_the_top`。
- **证据**: `nsh-core-0.9.0` `element/ambient.rs` (`spawn`) 与 `element/reactive.rs` (`Owner::scope`)；`src/pages/mail_reader.rs` `open_preview` 切换附件卡死在 `Loading` 的修复与 `tests/mail_engine.rs` 回归测试。
