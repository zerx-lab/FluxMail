---
id: carddav-ntlm-connection
kind: decision
summary: CardDAV 的 HTTP NTLM 每个请求在同一连接上走完三步握手,依赖 agent 每主机只留一条空闲连接加交换锁;服务器在 NTLM 质询里回 Connection: close 即报 Protocol 错误
anchors: [crates/fluxmail-carddav/src/http.rs, crates/fluxmail-carddav/src/auth.rs]
verified: 2026-12-03
---

## 结论
HTTP NTLM 认证的是连接而不是请求。FluxMail 不在 `fluxmail-net` 里做连接绑定，而是让 CardDAV 的 HTTP agent 每主机只保留一条空闲连接，并用交换锁串行化请求，让 NEGOTIATE/CHALLENGE/AUTHENTICATE 落在同一连接上。

## 如何应用
- 改 CardDAV HTTP agent 的连接池大小或并发时，NTLM 会失效，先改认证方式。
- 服务器在 401 质询里带 `Connection: close` 时无法完成 NTLM,这是显式的 Protocol 错误，不要加重试。
- 认证方案先发 Basic,再按 401 质询选 Digest > NTLM > Basic,选中后后续请求沿用。

## 证据
2026-12-03 NtlmAuth 切片实现，假 CardDAV 服务器按连接保存 NTLM 状态并独立校验 proof 与 MIC。
