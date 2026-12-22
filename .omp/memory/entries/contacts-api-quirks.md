---
id: contacts-api-quirks
kind: fact
summary: Google People:syncToken 约 7 天过期回 400/410 须全量重拉且绑定 personFields;etag 冲突是 400 非 412;成员需 batchGet;缺作用域 403 ACCESS_TOKEN_SCOPE_INSUFFICIENT,项目未启用 API 403 SERVICE_DISABLED。Graph:contactFolders 不列默认文件夹;delta 按文件夹;无 UID 查找(重试会重复)、无分组、无删照片
anchors: [crates/fluxmail-gmail/src/contacts.rs, crates/fluxmail-gmail/src/contacts/person.rs, crates/fluxmail-graph/src/contacts.rs, crates/fluxmail-graph/src/contacts/contact.rs]
verified: 2026-12-03
---

## Google People
- `people.connections.list` 的 `syncToken` 约 7 天失效，返回 400 `EXPIRED_SYNC_TOKEN`(也可能 410),只能全量重拉;token 与首次的 `personFields` 绑定，改字段集也要全量重拉。
- `updateContact` 的 etag 冲突返回 400 `FAILED_PRECONDITION`,不是 412。
- `contactGroups.list` 不返回成员;用 `contactGroups.batchGet` 带 `maxMembers`,改成员走 `members:modify`,只同步 `USER_CONTACT_GROUP`。成员变化不保证改动组 etag,组卡 etag 须混入成员哈希。
- 旧授权缺 `https://www.googleapis.com/auth/contacts` 返回 403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`,按 Unsupported 处理，邮件不受影响。
- 登录所用 Cloud 项目未启用 People API 返回 403 `SERVICE_DISABLED`(旧格式 `accessNotConfigured`),`metadata` 带 `consumer` 与 `activationUrl`;按 Unsupported 处理并附启用链接，只能在 Cloud Console 启用(2026-12-19 真实账号实测，项目 620622700208)。

## Microsoft Graph
- `GET /me/contactFolders`(v1.0)不返回默认“联系人”文件夹。先用 `contactFolders/contacts`,不认时退回 `GET /me/contacts?$top=1&$select=parentFolderId`。
- 增量只有 `contactFolders/{id}/contacts/delta`;删除是 `@removed`;deltaLink 失效回 410 或 `syncStateNotFound`,按文件夹全量重拉。
- 没有 `UID` 字段，也不能按 UID 查；版本是 `changeKey`,并发冲突只能先 GET 比对再 PATCH。上传应答丢失后重试会建出第二张卡。
- 没有分组和删除照片的接口;照片走 `/contacts/{id}/photo/$value`,每张卡读一次，只写 JPEG/PNG。

## 证据
2026-12-03 两家官方文档 + `fluxmail-gmail`、`fluxmail-graph` 的假服务器测试;除上面注明的一项外未连真实账号。
