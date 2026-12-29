---
id: cn-imap-quirks
kind: gotcha
summary: 网易 163/126/yeah 登录后不发 IMAP ID 就拒绝 SELECT(Unsafe Login);QQ 邮箱声明 IDLE 但实测不推送 EXISTS,新邮件到达后 SELECT 的 UIDNEXT 可能滞后,无 CONDSTORE/UNSELECT;疑似拒绝 UID SEARCH 里的 4294967295,无上界区间发 n:*
anchors: [crates/fluxmail-imap/src/session.rs, crates/fluxmail-engine/src/driver/imap/sync.rs, crates/fluxmail-engine/src/driver/imap/listen.rs]
verified: 2026-12-09
ttl_days: 90
---

## 网易(Coremail)
- 登录后须发 RFC 2971 `ID ("name" ... "version" ...)`,否则 `SELECT` 回 `NO SELECT Unsafe Login`。
- 改登录流程时保留:能力里有 `ID` 就在登录后、任何 `SELECT` 前发送。服务器拒绝 ID 不算登录失败(有测试覆盖)。

## QQ(`imap.qq.com:993`,`QQMail XMIMAP4Server`)
- 登录后才声明 `IDLE`,完整能力为 `IMAP4 IMAP4rev1 XLIST MOVE IDLE XAPPLEPUSHSERVICE NAMESPACE CHILDREN ID UIDPLUS COMPRESS=DEFLATE`。
- 接受 `IDLE` 并回 `+ idling`,但 SMTP 投递或 `APPEND` 到达后 20s 内不推 `* n EXISTS`,`DONE` 时也不推；重新 `SELECT INBOX` 才看到增长。收信只能靠轮询(默认 120s)或用户刷新。
- 到达后 `[UIDNEXT]` 可能仍是旧值，小于新邮件的实际 UID。改 `fetch_arrived` 时保留 `selected.exists > before.exists` 判断；手动刷新(`Scope::Full { force_fetch: true }`)与定向同步(`Scope::Only`)无条件 `UID FETCH (newest.uid + 1):*`。
- 无 `UNSELECT` 时 `status()` 发 `NOOP`;若没推 `EXISTS`,不得用旧 `selected.exists` 覆盖 `STATUS` 返回的更大值。

- 会暂时隐藏已有邮件:`EXISTS`、`SEARCH`、`FETCH` 都不含它们，几分钟到几小时后以原 UID 恢复([一位用户实测](https://github.com/gopkg-dev/damail/issues/95))。`EXISTS` 的增长若不能用新到邮件解释，须在已存区间里找回，且不当新邮件提醒。
- 开放区间发 `UID SEARCH UID n:*`,不发 `n:4294967295`:后者疑似被回 `BAD UID SEARCH parameters`,整轮同步失败。依据是 2026-12-27 应用日志(9 次拒绝，`lasting_gap` 从未成功),未直连逐条验证。`n:*` 会带回小于 n 的最新一封，`search_range` 按区间裁掉。

## 阿里邮箱
- 疑似不支持 `UID SEARCH UID a:b`(回 `BAD invalid command or parameters`)。被拒后本次会话改用 `UID FETCH a:b (UID)`。这是推断，未直连验证。

## 证据
`session.rs` 的 `ID (\"name\" \"FluxMail\" ...)` 及 `tests.rs` 的 ID 测试;2026-12-09 直连 `imap.qq.com:993` 实测(含开/关 `COMPRESS=DEFLATE` 两组)。
