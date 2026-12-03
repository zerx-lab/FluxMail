---
id: pgp-crate-quirks
kind: gotcha
summary: pgp 0.21.1:锁定私钥签名只报 invalid input(先查 is_encrypted 返回 PassphraseRequired);v6 有效期在直接密钥签名里;secret::export 忽略 public 参数，吊销/续期后用 Crypto::update_secret 同步
anchors: [crates/fluxmail-crypto/src/pgp/lifecycle.rs, crates/fluxmail-crypto/src/pgp/keys.rs, crates/fluxmail-crypto/src/pgp/secret.rs]
verified: 2026-12-03
---

## 结论
- 用口令保护且未解锁的私钥签名时，pgp 0.21.1 只返回泛化的 `invalid input`。签名前先检查 `is_encrypted()`,自己返回 `PassphraseRequired`,否则用户看到的错误无意义。
- v6 密钥(RFC 9580)的有效期等属性在直接密钥签名里，不在用户 ID 自签名里;读有效期、续期都要处理直接密钥签名，否则 v6 显示"永不过期"。
- `pgp::secret::export` 忽略 `public` 参数，存储的私钥会保留旧自签名。吊销、续期后用 `Crypto::update_secret(secret, public)` 把公钥新签名拷进已存私钥(受保护的私钥无需口令)。
- `SignatureConfig::from_key` 不加任何子包：创建时间、issuer fingerprint、吊销原因要手动设置。

## 证据
2026-12-03 PgpLifecycle 切片实现吊销、续期、改口令与 v6 生成时踩到并加了测试。
