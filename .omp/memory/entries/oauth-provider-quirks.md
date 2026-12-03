---
id: oauth-provider-quirks
kind: fact
summary: OAuth 服务商怪癖:Entra 拒绝 [::1] 回调(重定向主机保持 localhost);设备码只给 Microsoft(Google 禁 Gmail 范围);Fastmail 令牌端点是 /oauth/refresh;Yandex 回调须精确匹配含端口,只能吊销设备令牌
anchors: [crates/fluxmail-oauth/src/provider.rs, crates/fluxmail-oauth/src/authorizer.rs, crates/fluxmail-oauth/src/revoke.rs]
verified: 2026-12-03
---
## 结论
- Microsoft Entra 的回调主机只认 `localhost`,`[::1]` 被拒;回环监听落到 IPv6 时 Microsoft/Yahoo 仍写 `localhost`,Google 可写 `[::1]`。
- 设备码授权(RFC 8628)只对 Microsoft 开放:Google 的设备流不允许 Gmail 范围。
- Fastmail 授权码与刷新共用 `https://api.fastmail.com/oauth/refresh`(`/oauth/token` 返回 403),且轮换刷新令牌。
- Yandex 要求回调地址逐字匹配(含端口),需 `Redirect::LoopbackPort` 或自定义 scheme;文档只支持吊销带 `device_id` 的令牌,所以登录时发 `device_id`/`device_name`。
- Yahoo/AOL 的吊销端点只见于 OpenID 元数据,请求形状按 RFC 7009 推定,未经官方文档证实。
## 如何应用
改服务商注册表、回调或吊销逻辑前先核对上述限制;新增服务商同样先查其回调匹配规则。
## 证据
2026-12-03 OAuthFlows/OAuthProviders 子代理查阅 Microsoft Learn、Google native-app、Fastmail RFC 8414 元数据与 Yandex ID 文档。
