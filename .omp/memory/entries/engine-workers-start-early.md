---
id: engine-workers-start-early
kind: gotcha
summary: Engine::new 立即为已配置账户启动同步线程,早于任何 subscribe;消费方须先 subscribe 再查 SyncStates/Mailboxes 快照,否则漏掉首轮事件
anchors: [crates/fluxmail-engine/src/engine.rs, crates/fluxmail-engine/src/shared.rs, src/store/mod.rs]
verified: 2026-12-01
ttl_days: 120
---

## 结论
`Engine::new(Services, EngineOptions)` 在返回前就启动 worker,首个 `SyncStateChanged` / `MailboxesChanged` 可能在宿主 `subscribe()` 之前发出。

## 如何应用
邮件 UI 接入时沿用 store 现有顺序:先 `subscribe`,再取 `Query::SyncStates`、`Mailboxes`、`Messages` 快照;`apply` 按 id 幂等覆盖。引擎测试的 `start()` 会卡住首次连接直到订阅建立。

## 证据
EngineCore 实现说明;`crates/fluxmail-engine/src/engine/tests.rs` 的 `start()`。
