---
id: jmap-server-quirks
kind: fact
summary: 自建 JMAP 差异:Cyrus 会话地址不带主机(/jmap/、wss:/jmap/ws/);James 拒绝 anchor、limit 上限 256、建邮箱带 role 键即拒;Stalwart 的 Mailbox/get(ids null)超过 maxObjectsInGet 时截断或回 requestTooLarge
anchors: [crates/fluxmail-jmap/src/session.rs, crates/fluxmail-jmap/src/read.rs, crates/fluxmail-jmap/src/folders.rs, crates/fluxmail-jmap/src/write.rs]
verified: 2026-12-29
ttl_days: 120
---

## 结论
- Cyrus 3.8–3.12 的 `apiUrl` 等是 `/jmap/` 这样的相对地址，WebSocket 是 `wss:/jmap/ws/`。按重定向后的会话地址补全，不得对 `{accountId}` 模板重新编码；跳转到其他主机时，不能让相对地址把凭据带过去。
- Apache James(3.8.2、3.9.0)对带 `anchor` 的 `Email/query` 回 `invalidArguments`，`limit` 最多 256，`canCalculateChanges` 恒为 false。去掉 anchor 重试成功才算不支持，之后按 `before` 时间翻页。
- James 的 `Mailbox/set` create 里只要出现 `role` 键就拒绝，值为 null 也一样。
- `Mailbox/query` 的 `queryState` 不能用来判断分页期间列表有没有变:Stalwart 会随邮件数变化,Cyrus 每页都可能不同。每页从上一页最后一个 id 开始取,对不上才重来。James 不理会 `position` 和 `limit`,总是回 `position: 0` 加全部 id(还附 `limit: 256`)。
- Stalwart 0.13.4、0.16.23 对 `ids: null` 静默截断，main 分支回 `requestTooLarge`。列表长度恰好等于上限时，改用 `Mailbox/query` 取全部 id 再分批读，否则会把没列出的本地文件夹删掉。

## 证据
2026-12-29 对照服务器源码:Cyrus `imap/http_jmap.c`、James `EmailQueryMethod.scala` 与 `MailboxSet.scala`、Stalwart `crates/jmap/src/mailbox/get.rs`。假服务器可选模拟以上行为，没有连接真实服务器。
