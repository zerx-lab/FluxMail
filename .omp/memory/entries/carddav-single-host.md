---
id: carddav-single-host
kind: decision
summary: fluxmail-carddav 只把凭据发往账户配置 URL 的主机,重定向或 href 指向其他主机即报 Protocol 错误;iCloud 这类跨主机服务商因此不可用,放宽前先设计按主机授权
anchors: [crates/fluxmail-carddav/src/http.rs]
verified: 2026-12-03
---

## 结论
`http.rs` 的 `allowed` 拒绝任何不在配置主机上的 URL(含 3xx 重定向与 PROPFIND 返回的 `href`)。

## 原因
CardDAV 请求带 Basic/Bearer 凭据,恶意或被劫持的服务器可借重定向把凭据引到别处。

## 如何应用
- 用户报 iCloud(`contacts.icloud.com` 重定向到 `pXX-contacts.icloud.com`)等同步失败时,这是已知限制,不是 bug。
- 要支持时,按服务商白名单或同注册域放行,不要整体关掉检查。

## 证据
2026-12-03 Contacts 子代理实现;`fluxmail-carddav/src/tests.rs` 的跨主机拒绝测试。
