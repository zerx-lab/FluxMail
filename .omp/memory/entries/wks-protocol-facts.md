---
id: wks-protocol-facts
kind: fact
summary: WKS 确认请求外层 multipart/signed,内层 application/vnd.gnupg.wks 部分是 ASCII 装甲的加密消息;keyserver 找到的提供方密钥签名状态为 Unverified,引擎接受 Valid/Unverified 但要求签名指纹等于该密钥
anchors: [crates/fluxmail-engine/src/engine/keys/wks.rs, crates/fluxmail-engine/src/parse/wks.rs]
verified: 2026-12-03
---

## 结论
- Web Key Directory 提交协议(draft-koch-openpgp-webkey-service)的确认请求:外层 `multipart/signed`,里面 `application/vnd.gnupg.wks`(旧实现用 `wkd`)部分的数据本身是 ASCII 装甲的加密消息,解密后才是 `type: confirmation-request` 键值行。
- 提交地址的密钥多半来自 WKD/keyserver,没有人工核验,签名状态是 Unverified。只接受 Valid 会让确认永远失败,所以同时接受 Unverified,但签名指纹必须等于提交地址密钥的指纹,且请求里的指纹、地址、sender 都要和待确认的发布一致。
- 确认在用户打开该邮件时(`received_body`)处理,同一请求只回复一次。

## 如何应用
改 WKS 解析或校验时保留这几条检查;测试里 `CryptoBox` 生成的指纹不是十六进制,要直接 `put_key` 一个十六进制指纹的密钥。

## 证据
2026-12-03 KeyPublish 切片实现与 `engine/keys/tests/publish.rs` 的 WKS 测试。
