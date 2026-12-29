---
id: answered-5xx-may-have-worked
kind: decision
summary: 服务器回 5xx 不代表没做成。单个文件夹、变更或名片的 5xx 只推迟它自己(is_put_off)，其余照常；新建文件夹与导入被推迟后，先认领服务器上的那份再列目录，最多让三次，否则会存两份、撤回移动、丢掉导入
anchors: [crates/fluxmail-engine/src/remote.rs, crates/fluxmail-engine/src/driver/store.rs, crates/fluxmail-engine/src/driver/store/replay.rs, crates/fluxmail-engine/src/engine/contacts/sync.rs]
verified: 2026-12-29
---

## 结论
- `RemoteError::answered` 区分“服务器答了 5xx”和“连不上”。带 `Retry-After` 的 5xx 仍按整台服务器暂停处理。
- `Round::await_adoption` 对所有被推迟的新建和导入都要标记，包括“现在不行”(`Deferred`)：它不说明上一次有没有做成。次数记在驱动里(`holds`)，只在真的跳过了列表或文件夹时才加；不能用 `queued_ops.attempts`，它把限流和断线也算进去。
- 被跳过或失败的文件夹、列表必须进 `failing` / `listing_failed`，由 worker 的 `refetch` 定时补上，否则账户会显示已同步却缺新邮件。
- 一直失败的条目排到最后并单独计数，否则它们每轮都用掉失败额度，正常的条目永远轮不到。
- 没读到详情的邮件以 `NewMessage::bare` 存入，补到详情前不按主题归会话：会话合并后拆不开。

## 证据
2026-12-29 四轮独立复审逐条得出，均有测试(`driver/store/tests.rs`、`engine/contacts/tests.rs`)。
