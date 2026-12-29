---
id: engine-test-barriers
kind: gotcha
summary: PushFlags 和发件箱处理都不发 Idle。发件测试等目标条目的结果事件或用 `settled` 作屏障，IMAP 正文请求用暂停点作屏障
anchors: [crates/fluxmail-engine/src/testing.rs, crates/fluxmail-engine/src/worker.rs, crates/fluxmail-engine/src/engine/tests.rs]
verified: 2026-12-29
ttl_days: 90
---

## 结论
- 等“本轮失败”前先等 `Syncing`，否则会误收之前推送留下的失败事件。worker 断线后会在同一轮内重连重试一次，成功且非完整同步时不发状态事件：先等到 `Failed` 再恢复网络。
- worker 每轮先发 `Idle` 再同步通讯录，等到 `Idle` 不代表本轮结束。要确认上一轮彻底结束，再发 `Sync` 并等 `Syncing`；不想让 worker 同步通讯录就用 `hold_next_list` 停住这一轮。
- 配置账户登录两次(验证一次、worker 一次)：断言 `connects()` 前先等首轮 `Idle`，且假服务器须有收件箱。
- `drain()` 之后仍可能收到命令之前发布的 `MessagesUpserted`。断言前按已存状态过滤(见 `engine/tags/tests.rs` 的 `upserted`)，否则偶发失败。
- `start` 只拦住一个账户的连接：多账户测试查 `sync_states`，数空闲事件会偶发挂起。`offline` 期间 worker 仍可能认领移动或计一次失败，要测“未发送的操作”用 `hold_next_connect`，或断网后先 `Sync` 并 `until_failed()`，等会话断掉再移动(否则撤销偶尔答 `Busy`)。
- 健康账户的成功 `PushFlags` 轮次只推标志。等 `Store` 调用或发显式 `Sync` 再等 `Idle`。上轮失败时，worker 会把下一次局部请求提升为完整同步。
- IMAP 在 LIST 前、邮箱之间和推送批次前处理排队请求。正文测试用 `hold_next_list` 暂停，再显式排入 `Request::Body`，避免测试线程调度引起的竞态。
- 离线首次连接失败后，连续的 `PushFlags` 可能合并。回滚测试等待首个 `Failed`，恢复连接后显式 `Sync`。
- 发件箱入队、撤回、重试和到期都由 `Control::Outbox` 或 `next_outbox` 单独处理，不触发同步，也不发 Idle；同步各步之间和配额等待期间同样会处理。发件测试按条目 ID 等 `MessageSent`、`OutgoingCanceled`、`DraftSaved` 或出箱失败状态；只看中间阶段时用 `outgoing/tests/undo.rs` 的 `settled`(worker 处理完发件箱后才应答的空请求)。
- 替换草稿的条目若草稿还有排队操作，会留到完整同步重放之后再发(`drain_ahead` 的 `held_back`)。
- 导入（`ImportMessages`）会唤起一轮 `PushFlags`，而每轮都会先重放队列。测试不能假定自己发的 `Sync` 才会带走导入，要等结果事件(`Rig::until_failed`)或只断言最终状态。
- 同一封邮件在 `MarkJunk`(或任何移动)排队后、同步结算前再次移动会报 `Error::MessageBusy`。连续标记同一封的测试在两次之间 `rig.sync()`。
- 离线时每个排队命令(复制、移动、删除)都会唤起一轮推送并各自报一次 `Failed(Unavailable)`。回滚测试要逐条消费这些失败，否则旧的失败会冒充恢复连接后那一轮的结果。检查队列中间状态的测试要离线进行(在线 worker 可能先把操作发走)，但移动未下载正文的邮件要在线(需先取正文)。

## 证据
`worker.rs` 的 `take_scope`、`drain_outbox`、`interlude`、`next_outbox_wake`，`driver/imap/sync.rs` 的 `sync_all` 和 `push_flags`，以及 `engine/tests.rs` 的 `flush` 和正文请求测试。
