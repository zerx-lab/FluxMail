---
id: attachment-archive
kind: decision
summary: 更早邮件的附件只存精简目录(attachment_archive，每账户上限 20,000 封)，不写 messages；用户要求不多占存储、即用即走，扫描由页面驱动、关页即停；结果并入附件中心主列表，用户嫌单独页面多余；Gmail 只扫“所有邮件”，续查位置用日期而非翻页令牌
anchors: [crates/fluxmail-engine/src/engine/attachments/archive.rs, crates/fluxmail-engine/src/driver/imap/archive.rs, crates/fluxmail-engine/src/driver/store/archive.rs, src/store/archive.rs]
verified: 2026-12-27
---

- 结论：检查只在服务器上的邮件时，只记附件名称、大小、主题、联系人和日期。点开某项才把那一封存进 `messages`，触发器随即删掉目录行。
- 原因：用户明确要求避免大量邮件占用存储与缓存，保证即用即走和服务稳定。写入 `messages` 会连带正文预取、全文索引和会话归并，实测约 45 KB/封。
- 展示：旧附件与已同步附件由同一条 SQL 排序分页，列表里以负数 `MessageId`(`ArchivedId::stand_in`)代表；预览、打开、保存前先 `OpenArchived` 换成真实邮件。不要再做单独视图。
- 扫描：引擎每次调用只做一批，附件目录与进度同一事务落盘。循环在 `src/store/archive.rs`，关闭附件中心或切换账户即停，不设常驻后台任务。
- 位置：IMAP 用 UID，UIDVALIDITY 变化即重来；其余用“日期:同秒已查数”，因为服务器的翻页令牌会过期。
- Gmail 归档邮件只在“所有邮件”里，所以只扫它；IMAP 上则排除“所有邮件”以免重复。
- POP3 只能整封下载，不支持。
- 应用：新增协议时实现 `StoreSession::archive_page`，不要改成写入 `messages`。
