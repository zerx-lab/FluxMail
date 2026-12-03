---
id: graph-contacts-facts
kind: fact
summary: Graph 联系人:v1.0 GET contactFolders 不列默认文件夹(用 contactFolders/contacts 或 /me/contacts 的 parentFolderId);delta 只有按文件夹;无 UID 查找(丢应答重试会建出重复卡)、无分组、无删除照片接口
anchors: [crates/fluxmail-graph/src/contacts.rs, crates/fluxmail-graph/src/contacts/contact.rs]
verified: 2026-12-03
---

## 结论
- `GET /me/contactFolders`(v1.0)不返回默认"联系人"文件夹(Graph 文档 known issue)。先用知名名 `contactFolders/contacts`,不认时退回 `GET /me/contacts?$top=1&$select=parentFolderId`。
- 增量只有 `contactFolders/{id}/contacts/delta`,没有整邮箱级;删除是 `@removed`;deltaLink 失效回 410 或 `syncStateNotFound` 类错误码，须按文件夹全量重拉。
- 联系人没有 `UID` 字段，也不能按 UID 查。身份是联系人 id,版本是 `changeKey`;并发冲突只能先 GET 比对 `changeKey` 再 PATCH。上传应答丢失后的重试会建出第二张卡(JMAP 能按 uid 去重,Graph 不能)。
- 没有联系人分组，没有删除照片的接口;照片读写走 `/contacts/{id}/photo/$value`,每张卡读一次(无"有照片"标志),只写 JPEG/PNG。

## 如何应用
改 Graph 联系人同步时按以上限制设计;别期待按 UID 去重或分组同步。

## 证据
2026-12-03 GraphContacts 切片(Graph 文档 + `fluxmail-graph` 假服务器测试);未连真实 Microsoft 账号验证。
