---
id: engine-test-barriers
kind: gotcha
summary: 引擎测试:SetFlags 只发 PushFlags,不产生 Syncing/Idle 事件,等 Idle 会挂住;用 FakeServer 的 Call 日志观察,以 Sync+等 Idle 作屏障;正文请求只在邮箱边界被服务
anchors: [crates/fluxmail-engine/src/testing.rs, crates/fluxmail-engine/src/worker.rs, crates/fluxmail-engine/src/engine/tests.rs]
verified: 2026-12-01
ttl_days: 90
---

## 结论
- 推送专用轮次(`Control::PushFlags`)不发同步状态事件:改标记后等 `Idle` 的测试会一直挂住。用 `flush()`(发 `Sync` 再等 `Idle`)当屏障,或等 FakeServer `Call` 日志里的 `Store`。
- 同步轮次只在邮箱之间检查 inbox:`FetchBody` 要等当前邮箱同步完。测试要把轮次停在 `list()`(`hold_next_list`)并用 `engine.shared.send(..)` 手动排入任务;从另一线程调 `body_of` 有竞态。

## 证据
2026-12-01 EngineOpt 子代理改写 `engine/tests.rs` 时的发现。
