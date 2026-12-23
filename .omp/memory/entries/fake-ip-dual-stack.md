---
id: fake-ip-dual-stack
kind: gotcha
summary: 本机代理(Surge/Clash TUN)Fake-IP 同时返回 198.18.0.0/15 与 IPv6 2001:2::/48;限制公网的 HTTP(证书、网站图标、一键退订)必须走 resolve_direct 的 DoH 复查，否则全部被判为非公网
anchors: [crates/fluxmail-host/src/unsubscribe.rs, crates/fluxmail-host/src/certificates.rs]
verified: 2026-12-19
---
结论：本机系统解析 github.com 得到 `198.18.0.233` 和 `2001:2::e0`,两者都是基准测试段,`is_public_ip` 拒绝。`is_fake_ip` 必须同时认这两个段，再用 DoH 拿真实地址并锁定拨号。

如何应用：新增"对外部提供的 URL 发请求"的 HTTP 客户端时，用 `restricted_agent_with_resolver` 加 `unsubscribe::resolve_direct`,不要只用 `restricted_agent`。

证据：网站图标功能上线后表 `site_icons` 一直为空;实测旧 `HttpCertificates` 对 github.com 报 "a certificate may only point to a public network destination",只认 v4 段时 `resolve_direct` 仍因 v6 假地址返回 Forbidden,补上 2001:2::/48 后取到 10942 字节图标。
