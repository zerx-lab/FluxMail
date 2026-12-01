---
id: engine-workers-start-early
kind: gotcha
summary: Engine::new 返回前已为配置好的账户启动同步线程。当前 store 先订阅再读 Accounts；邮件消费者也须在订阅后读取 SyncStates 和 Mailboxes 快照
anchors: [crates/fluxmail-engine/src/engine.rs, crates/fluxmail-engine/src/shared.rs, src/store/mod.rs]
verified: 2026-12-01
ttl_days: 120
---

## 结论
`Engine::new(Services, EngineOptions)` 在返回前就启动 worker,首个 `SyncStateChanged` / `MailboxesChanged` 可能在宿主 `subscribe()` 之前发出。

## 如何应用
`Store::session` 当前先订阅再查 `Accounts`，只消费账户事件。邮件消费者接入时须在订阅后读取 `SyncStates`、`Mailboxes` 及所需的邮件快照，再按事件顺序更新。

## 证据
`Engine::new` 在返回前调用 `Shared::start_worker`。`engine/tests.rs` 的 `start` 用首次连接屏障固定订阅时机。`src/store/mod.rs` 的 `session` 与 `apply` 给出当前消费范围。
