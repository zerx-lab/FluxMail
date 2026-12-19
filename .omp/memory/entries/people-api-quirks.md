---
id: people-api-quirks
kind: fact
summary: Google People API:syncToken 约 7 天过期回 400 EXPIRED_SYNC_TOKEN(或 410)须全量重拉且绑定首次 personFields;updateContact etag 冲突是 400 FAILED_PRECONDITION 非 412;contactGroups.list 不带成员需 batchGet+maxMembers;缺 contacts 作用域回 403 ACCESS_TOKEN_SCOPE_INSUFFICIENT;OAuth 项目未启用 API 回 403 SERVICE_DISABLED
anchors: [crates/fluxmail-gmail/src/contacts.rs, crates/fluxmail-gmail/src/contacts/person.rs]
verified: 2026-12-19
---

## 结论
- `people.connections.list` 的 `syncToken` 约 7 天失效，返回 400 `EXPIRED_SYNC_TOKEN`(也可能 410),只能全量重拉;token 与首次请求的 `personFields` 绑定，改字段集也要全量重拉。
- `updateContact` 带 etag 的并发冲突返回 400 `FAILED_PRECONDITION`,不是 HTTP 412。
- `contactGroups.list` 不返回成员;成员要 `contactGroups.batchGet` 带 `maxMembers`,改成员走 `members:modify`。只同步 `USER_CONTACT_GROUP`。
- 成员变化不保证改动组的 etag,组卡 etag 须自行混入成员哈希。
- 旧授权缺 `https://www.googleapis.com/auth/contacts` 时返回 403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`,按 Unsupported 处理，邮件不受影响。
- FluxMail 登录所用 Google Cloud 项目未启用 People API 时返回 403 `SERVICE_DISABLED`(旧格式 `accessNotConfigured`),ErrorInfo `metadata` 带 `consumer`(projects/N)与 `activationUrl`;按 Unsupported 处理并在文字中附启用链接。只能在 Cloud Console 启用，代码无法绕过。2026-12-19 真实账号实测(项目 620622700208)。

## 如何应用
改 Gmail 联系人同步的错误分类、增量或分组逻辑时按以上状态码判断，别按通用 HTTP 语义猜。

## 证据
2026-12-03 RestContacts 切片(Google 文档 + `fluxmail-gmail/src/contacts/tests.rs` 假服务器测试);未连真实 Google 账号验证。
