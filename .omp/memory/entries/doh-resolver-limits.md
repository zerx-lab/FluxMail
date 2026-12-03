---
id: doh-resolver-limits
kind: fact
summary: DoH JSON 接口差异:doh.pub 不支持 SRV 查询(400),不能作默认解析器;Google/AliDNS 用 /resolve,Cloudflare 用 /dns-query;发现阶段顺序中 Microsoft v2 必须最后(会发送完整地址)
anchors: [crates/fluxmail-autoconfig/src/lib.rs, crates/fluxmail-autoconfig/src/dns.rs]
verified: 2026-12-03
---
## 结论
- DNSPod `doh.pub` 的 JSON 接口对 `type=SRV`/`33` 返回 400 `UrlParameterError`(MX/A/TXT 正常);SRV 是发现的一半,所以默认列表只有 Cloudflare → Google → AliDNS。
- 路径:Cloudflare `cloudflare-dns.com/dns-query`,Google `dns.google/resolve`,AliDNS `dns.alidns.com/resolve`。
- 发现阶段顺序:文档 → JMAP → SRV → MX → POX → Microsoft v2。Microsoft v2 发送完整地址,新增阶段必须放在它之前。
## 如何应用
不要把 doh.pub 加进 `DEFAULT_RESOLVERS` 或传给 `with_resolvers`;加发现阶段时保持 Microsoft 最后。
## 证据
2026-12-03 AutoconfigCore 子代理用 curl 实测四个端点。
