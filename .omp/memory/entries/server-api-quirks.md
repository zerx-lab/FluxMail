---
id: server-api-quirks
kind: fact
summary: iCloud IMAP 常用本地部分，SMTP 必须用完整地址；Graph messageRule PATCH 整体替换 conditions/actions；Gmail 过滤器无 update；JMAP 状态随计数变化，延迟发送靠 HOLDFOR；SMTP FUTURERELEASE 不可撤回
anchors: [crates/fluxmail-autoconfig/src/presets.rs, crates/fluxmail-engine/src/engine/outgoing/relay.rs, crates/fluxmail-graph/src/rules.rs, crates/fluxmail-graph/src/vacation.rs, crates/fluxmail-gmail/src/rules.rs, crates/fluxmail-jmap/src/folders.rs, crates/fluxmail-jmap/src/write.rs, crates/fluxmail-smtp/src/plan.rs]
verified: 2026-12-21
---

## 结论
- [Apple 邮件服务器设置](https://support.apple.com/102525)：iCloud IMAP 一般用地址的本地部分，SMTP 必须用完整地址。收发共用用户名设置时，仅对 Apple SMTP 将匹配账户的短用户名展开，不覆盖自定义登录名。
- Graph `messageRule` 的 PATCH 把 `conditions`/`exceptions`/`actions` 当整体替换，改一条动作也要发完整对象。
- Graph 没有"加旗标"规则动作(`markImportance` 不是旗标);`headerContains` 匹配整个头部块，不能限定头名。两者 FluxMail 以 Unsupported 拒绝。
- Graph 自动回复只接受未来时间段，`scheduled` 必须同时给起止。引擎侧若只给一端需自行补"现在"。
- Graph、Gmail、JMAP 的自动回复都表达不了回复间隔(`days`/`seconds`)、发件身份和 `fcc`:写入时任一有值即 Unsupported,读回为 `None`;需要这些时规则宿主回退本机或 Sieve。
- Gmail `users.settings.filters` 没有 update:改规则 = 先建新再删旧(失败时旧规则还在)，规则 id 因此变化。转发动作要求地址已在 Gmail 验证，否则服务器报错。
- JMAP `Mailbox/changes` 的状态串在邮件计数变化时也会前进，缓存的文件夹计数要随 `updated` 重新读取。
- JMAP `EmailSubmission` 没有 `holdUntil` 属性：延迟发送是 `envelope.mailFrom.parameters` 里的 SMTP `HOLDFOR`,上限看能力里的 `maxDelayedSend`(RFC 8621 §1.3.2、§7);取消用 `undoStatus: canceled`。
- JMAP 共享(RFC 9670):principals 能力的 accountId 取 `primaryAccounts["urn:ietf:params:jmap:principals"]`,缺则回退主邮件账户;带 `role` 建邮箱而该 role 已被占用时服务器回 `invalidProperties: ["role"]`,引擎映射为 Unsupported。
- Graph 延迟发送的邮件在到点前留在 Outbox 文件夹,按 `internetMessageId` 找到并删除即取消发送;`/me?$select=` 的逗号客户端不做百分号编码。
- SMTP `FUTURERELEASE`(RFC 4865)交给服务器后无法撤回：只在声明的最大间隔与最晚日期内使用，并标记条目不可取消。

## 如何应用
改这些驱动的规则、自动回复或文件夹同步前先核对上述限制；新增服务器规则映射同样先查官方文档。

## 证据
Microsoft Learn `messagerule-update`、`messageruleactions`、`messagerulepredicates`、`automaticrepliessetting`;Google `users.settings.filters`、`VacationSettings`;RFC 8621 §1.3.2/§2.2/§7、RFC 4865。2026-12-03 RulesApi、JmapDriver2、ScheduledSend 子代理按文档实现并用假服务器测试。未核实：`sentToAddresses` 是否覆盖 Cc、共享邮箱委托能否写 `mailboxSettings`。
