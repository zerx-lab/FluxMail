---
id: engine-workers-start-early
kind: gotcha
summary: Engine::new 返回前已启动已配置账户的同步线程。Store 先订阅，再取 Accounts、Mailboxes、SyncStates 和 Outbox 快照，随后消费事件
anchors: [crates/fluxmail-engine/src/engine.rs, crates/fluxmail-engine/src/shared.rs, src/store/mod.rs]
verified: 2026-12-11
ttl_days: 120
---

## 结论
`Engine::new(Services, EngineOptions)` 在返回前就启动 worker,首个 `SyncStateChanged` / `MailboxesChanged` 可能在宿主 `subscribe()` 之前发出。

## 如何应用
`Store::session` 先订阅，再取 `Accounts`、`Mailboxes`、`SyncStates` 和 `Outbox` 快照，最后按接收顺序应用事件。新增事件消费者也应在订阅后读取需要的初始快照。

## 证据
`Engine::new` 在返回前调用 `Shared::start_worker`。`engine/tests.rs` 的 `start` 用首次连接屏障固定订阅时机。`src/store/mod.rs` 的 `session` 与 `apply` 给出当前消费范围。
