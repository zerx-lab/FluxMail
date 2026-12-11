---
id: arrival-hooks-per-round
kind: decision
summary: 新邮件到达类钩子(回复提醒取消、IMAP 正文预取)挂在 worker 每轮同步末按轮运行,不挂某个驱动的 store_items;定时任务(snooze、回复提醒到期、保留策略)共用 snooze::round 计时线程
anchors: [crates/fluxmail-engine/src/worker.rs, crates/fluxmail-engine/src/engine/snooze.rs, crates/fluxmail-engine/src/engine/reminders.rs, crates/fluxmail-engine/src/engine/retention.rs, crates/fluxmail-engine/src/driver/imap/prefetch.rs]
verified: 2026-12-11
---

## 结论
- 邮件入库路径分散:IMAP、POP3、store 驱动(JMAP/Gmail/Graph)、transfer、outgoing 各自调用 `insert_messages`。挂在单一驱动的入库函数会漏掉其他来源。
- 所以 `reminders::cancel_answered` 在 `worker.rs` 每轮同步后运行,按轮扫描。
- `Worker::prefetch` 在每轮成功的完整同步及点名邮箱的 `Scope::Only` 轮后运行 `Driver::prefetch`(默认空操作,只有 IMAP 实现):服务器无 PREVIEW 时按 `BATCH`/`PASS` 与 `EngineOptions::prefetch_bytes`(默认 256 KiB)经 `serve::prefetch_body` 预取填预览:小于上限的整封取，更大的 multipart 只取上限内的文本段(跳过附件),超大单段或加密邮件跳过;`BODY.PEEK[]` 不标已读，下载前经 `between` 让出给用户请求。`testing::manual_sync` 把 `prefetch_bytes` 设为 0 以保持既有测试的服务器调用计数，新测试自行打开。
- 引擎里的定时行为不另起线程:`engine/snooze.rs` 的 `round` 同时处理 snooze 到期、回复提醒到期和保留策略(间隔 3600 秒,上次运行时间存在 `shared.retention_ran`,用注入时钟)。

## 如何应用
新增"到达时做某事"的逻辑放到 worker 轮次末;新增周期任务挂进 `snooze::round`,不要新建计时线程。

## 证据
2026-12-03 MailOrgB 切片(模板、回复提醒、保留策略)实现与 `--stress-count 40` 测试。
