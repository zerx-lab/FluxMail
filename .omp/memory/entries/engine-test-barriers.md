---
id: engine-test-barriers
kind: gotcha
summary: 健康账户的 PushFlags 通常不发 Idle。测试用显式 Sync 等 Idle 作屏障；IMAP 正文请求在轮次的暂停点处理
anchors: [crates/fluxmail-engine/src/testing.rs, crates/fluxmail-engine/src/worker.rs, crates/fluxmail-engine/src/engine/tests.rs]
verified: 2026-12-02
ttl_days: 90
---

## 结论
- 健康账户的成功 `PushFlags` 轮次只推标志。等 `Store` 调用或发显式 `Sync` 再等 `Idle`。上轮失败时，worker 会把下一次局部请求提升为完整同步。
- IMAP 在 LIST 前、邮箱之间和推送批次前处理排队请求。正文测试用 `hold_next_list` 暂停，再显式排入 `Request::Body`，避免测试线程调度引起的竞态。
- 离线首次连接失败后，连续的 `PushFlags` 可能合并。回滚测试等待首个 `Failed`，恢复连接后显式 `Sync`。测试发件时等目标邮件的 `MessageSent`、`DraftSaved` 或失败事件。

## 证据
`worker.rs` 的 `take_scope`，`driver/imap/sync.rs` 的 `sync_all` 和 `push_flags`，以及 `engine/tests.rs` 的 `flush` 和正文请求测试。
