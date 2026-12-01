---
id: imap-crate-quirks
kind: gotcha
summary: imap 3.0.0-alpha.15 遇畸形应答会 panic(catch_unwind 转 Unreachable);不能登录前 STARTTLS;IDLE 失败后 Handle::drop 会阻塞,失败一律当 Unreachable;imap-proto 引号名保留转义需 unquote
anchors: [crates/fluxmail-imap/src/session.rs, crates/fluxmail-imap/src/starttls.rs, crates/fluxmail-imap/src/login.rs, crates/fluxmail-imap/src/mailbox.rs, crates/fluxmail-imap/src/transport.rs]
verified: 2026-12-01
ttl_days: 90
---

## 结论
- `imap` 3.0.0-alpha.15 的解析在某些畸形服务器应答上 panic。`ImapSession::run` 把每条命令包在 `catch_unwind` 里,panic 变成 `RemoteErrorKind::Unreachable`(会话随之丢弃)。
- 该 crate 无法发 STARTTLS 后把套接字交回;`starttls.rs` 自己完成明文问候与升级,TLS 流交给 `imap::Client::new` 时不再读问候,用 `login::open_greeted`。
- `idle::Handle::init` 遇到非 `+` 首行会 `unreachable!()`,`Handle::drop` 在 init 失败后仍发 `DONE` 并阻塞到 io 超时:`idle()` 把所有非 Unreachable 失败都转成 Unreachable,会话丢弃。
- 该 crate 每次读都会重设套接字超时,IDLE 等待会被 keepalive 行续命;`transport.rs` 的 `Wire` 把读超时实现成总截止时间。
- imap-proto 的引号字符串解析保留 `\\`、`\"` 转义:邮箱名与分隔符要经 `mailbox::unquote` 再用于 SELECT。
- `run_command_and_read_response` 遇到解析不了的行当作 BYE,表现为 Unreachable 而不是 Protocol。

## 如何应用
升级 imap 版本或换库时重新核对这两点;不要去掉 catch_unwind,也不要让 `[profile]` 设 `panic = "abort"`(会让它失效)。

## 证据
`session.rs` 的 `ImapSession::run`;`starttls.rs`、`login.rs::open_greeted`。
