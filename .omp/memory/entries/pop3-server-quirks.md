---
id: pop3-server-quirks
kind: gotcha
summary: Gmail POP 声明 EXPIRE 0，不得据此发 DELE(近期模式下会进废纸篓);QQ 对密码错、登录过频、系统忙回同一句话;某封 RETR 每次断线须绕过;saslauthd 后的服务器声明 SCRAM/NTLM 却只能验 PLAIN;UTF8 只能在登录前发
anchors: [crates/fluxmail-engine/src/driver/pop3.rs, crates/fluxmail-engine/src/driver/pop3/download.rs, crates/fluxmail-engine/src/pop.rs, crates/fluxmail-pop3/src/session.rs, crates/fluxmail-engine/src/sasl.rs]
verified: 2026-12-29
---

## 结论
- 删不删服务器上的邮件只看用户选的保留方式。`EXPIRE 0` 只表示服务器可能删(RFC 2449);[Google 说明](https://knowledge.workspace.google.com/admin/sync/how-does-pop-work-in-gmail)近期模式下 `DELE` 会把邮件移到废纸篓。
- [QQ](https://help.mail.qq.com/detail/0/1023) 用同一句话表示密码错误、登录频率受限和系统繁忙，建议隔 10–15 分钟再登录。同步过的账户先按“暂时连不上”等 15 分钟，持续 2 小时才算密码被拒；新账户直接报登录被拒。
- 有的服务器每次下载到某封异常邮件就断线([Kerio](http://manuals.gfi.com/en/kerio/connect/content/troubleshooting/pop3-connection-fails-during-download-415.html))。同一 UIDL 失败 3 次后先收其余邮件，再每小时重试它。
- worker 遇到 `Unreachable` 会丢弃 POP 驱动，跨轮的失败次数要存进 `pop::History`(收件箱的同步状态)，不能放在驱动里。
- [Postfix + saslauthd](https://www.postfix.org/SASL_README.html) 可能声明 SCRAM/NTLM 却只能验 PLAIN/LOGIN：仅在 TLS 下、且服务器签名没有验证失败时，改用密码再试一次。
- `UTF8` 只能在登录前发送(RFC 6856)，`CAPA` 里有就发，被拒不算失败。

## 证据
2026-12-29 审查按文档与公开案例得出，用假服务器测试，没有连接真实服务器。QQ 在 POP3 上的原文未直连核实。
