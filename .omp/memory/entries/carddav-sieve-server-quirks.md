---
id: carddav-sieve-server-quirks
kind: gotcha
summary: sabre/dav(Nextcloud、Baikal)里一张坏卡会让整个 addressbook-multiget 回 500，须改逐张 GET;Xandikos 失效的 sync-token 回 412;CardDAV 只有 500 算服务器已答复;Cyrus Sieve 默认按 modified UTF-7 认文件夹名，用 mailboxexists 在运行时选名
anchors: [crates/fluxmail-carddav/src/session.rs, crates/fluxmail-carddav/src/http.rs, crates/fluxmail-engine/src/engine/contacts/sync.rs, crates/fluxmail-engine/src/engine/rules/script.rs]
verified: 2026-12-29
---

## 结论
- [sabre/dav](https://github.com/sabre-io/dav/issues/1679) 转换不了某张已存卡片(如缺 `VERSION`)时，整个 multiget 回 500，单独 GET 那张也回 500。改逐张 GET 后只损失这一张。
- 上传或删除某张卡片回 500 时，该卡保持待发，其余照常上传和拉取；502–504 仍视为整台服务器不可用。服务器可能已存下却回 500，拉取时要跳过待发卡片的 href，否则会多出一份。
- Xandikos 对失效 token 回 412 加 `valid-sync-token`，不是 403/409。
- Cyrus 的 [`sieve_utf8fileinto`](https://github.com/cyrusimap/cyrus-imapd/blob/master/lib/imapoptions/sieve_utf8fileinto) 默认关闭且不对外声明，非 ASCII 文件夹要用 modified UTF-7。脚本先测 UTF-8 名，不存在且 UTF-7 名存在时才用后者。

## 证据
2026-12-29 按服务器源码和公开案例得出，用假服务器测试，没有连接真实服务器。
