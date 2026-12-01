---
id: imap-wire-gotchas
kind: gotcha
summary: fluxmail-imap 是自写协议层(不再用 imap crate);COMPRESS 启用时 OK 之后已缓冲字节须交给解压层;非 ASCII 的 LOGIN 凭据必须用 literal;STORE 先清后设,UNCHANGEDSINCE 拒绝见 [MODIFIED]
anchors: [crates/fluxmail-imap/src/client.rs, crates/fluxmail-imap/src/deflate.rs, crates/fluxmail-imap/src/login.rs]
verified: 2026-12-01
ttl_days: 90
---

## 结论
- `fluxmail-imap` 已脱离 `imap`/`imap-proto` crate,协议层在 `client.rs`/`command.rs`/`response.rs`;旧的 catch_unwind 守卫与 `Handle::drop` 阻塞坑不再存在。
- COMPRESS=DEFLATE:`OK` 之后读缓冲里已有的字节必须交给 `Deflate::new(received)`,否则丢字节;解压输出满时输入可能耗尽但仍有积压,要继续读。
- LOGIN 的用户名/密码含非 ASCII 时不能用 quoted string,必须 `{n}` literal。
- `STORE` 清与设分两条命令,先清后设;CONDSTORE `UNCHANGEDSINCE` 被拒的 uid 在 `[MODIFIED …]` 里。

## 原因
alpha 版 imap crate 遇畸形应答会 panic,且缺 QRESYNC/COMPRESS/NOTIFY/BINARY 等扩展,W1 改为自写。

## 证据
`crates/fluxmail-imap/src/tests/features.rs` 的 COMPRESS 大 literal 往返、LOGIN literal、条件 STORE 测试。
