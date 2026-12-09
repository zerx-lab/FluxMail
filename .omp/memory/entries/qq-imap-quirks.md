---
id: qq-imap-quirks
kind: fact
summary: QQ 邮箱 XMIMAP4Server 登录后声明 IDLE 但实测不实时推送 EXISTS(SMTP 与 APPEND 到达后 20s 内及 DONE 均无推送),且新邮件到达后 SELECT 的 UIDNEXT 可能滞后小于实际新邮件 UID;无 CONDSTORE/UNSELECT
anchors: [crates/fluxmail-engine/src/driver/imap/sync.rs, crates/fluxmail-engine/src/driver/imap/listen.rs]
verified: 2026-12-09
ttl_days: 60
---

## 结论
- `imap.qq.com:993`（`QQMail XMIMAP4Server`）未登录能力不含 `IDLE`，登录后声明 `IMAP4 IMAP4rev1 XLIST MOVE IDLE XAPPLEPUSHSERVICE NAMESPACE CHILDREN ID UIDPLUS COMPRESS=DEFLATE`（无 `CONDSTORE`、`NOTIFY`、`UNSELECT`）。
- 服务器接受 `IDLE` 并回 `+ idling`，但新邮件（实测真实 SMTP 投递及 IMAP `APPEND`）到达后 20s 内不会推送 `* n EXISTS`，发 `DONE` 时也只回 `OK IDLE terminated!`；重新 `SELECT INBOX` 才能看到新增长的 `EXISTS`。
- 新邮件到达后 `SELECT INBOX` 返回的 `[UIDNEXT]` 可能仍停留在旧值（小于新邮件实际 UID），拉取依赖 `selected.exists > before.exists` 分支。

## 如何应用
- 不能指望 QQ 邮箱靠标准 IMAP `IDLE` 实现秒级实时收信，只能依赖轮询周期（默认 `poll_interval = 120s`）或用户刷新。
- 无 `UNSELECT` 时 `status()` 发 `NOOP` 后若 `NOOP` 未推送 `EXISTS`，不得用旧 `selected.exists` 覆盖 `STATUS` 返回的更大 `exists`。
- 改动 `fetch_arrived` 时不可假设 `selected.uid_next` 总是严格大于最新邮件 UID：保留 `exists` 增长判断，且手动刷新（`Scope::Full { force_fetch: true }`）与定向同步（`Scope::Only`）无条件执行 `UID FETCH (newest.uid + 1):*`。
## 证据
2026-12-09 对 `imap.qq.com:993` 的直连协议实测（含开/关 `COMPRESS=DEFLATE` 两组对比）。
