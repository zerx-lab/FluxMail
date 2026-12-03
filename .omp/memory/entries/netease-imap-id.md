---
id: netease-imap-id
kind: gotcha
summary: 网易 163/126/yeah 登录后不发 IMAP ID 命令就拒绝 SELECT(Unsafe Login);fluxmail-imap 在服务器声明 ID 时登录后立即发送
anchors: [crates/fluxmail-imap/src/session.rs]
verified: 2026-12-03
ttl_days: 90
---

## 结论
网易邮箱(Coremail)要求客户端在登录后发 RFC 2971 `ID ("name" ... "version" ...)`,否则 `SELECT` 回 `NO SELECT Unsafe Login`。

## 如何应用
改登录流程时保留这一步:能力里有 `ID` 就在登录后、任何 `SELECT` 前发送。服务器拒绝 ID 不算登录失败(有测试覆盖)。

## 证据
`crates/fluxmail-imap/src/session.rs` 的 `ID (\"name\" \"FluxMail\" ...)`;`tests.rs` 中的 ID 测试。
