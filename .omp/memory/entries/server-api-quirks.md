---
id: server-api-quirks
kind: fact
summary: Graph messageRule PATCH 整体替换 conditions/actions,无旗标动作,headerContains 不分头名，定时自动回复须起止俱全;Gmail 过滤器无 update、转发需已验证地址;JMAP Mailbox/changes 的状态随计数变化
anchors: [crates/fluxmail-graph/src/rules.rs, crates/fluxmail-graph/src/vacation.rs, crates/fluxmail-gmail/src/rules.rs, crates/fluxmail-jmap/src/folders.rs]
verified: 2026-12-03
---

## 结论
- Graph `messageRule` 的 PATCH 把 `conditions`/`exceptions`/`actions` 当整体替换，改一条动作也要发完整对象。
- Graph 没有"加旗标"规则动作(`markImportance` 不是旗标);`headerContains` 匹配整个头部块，不能限定头名。两者 FluxMail 以 Unsupported 拒绝。
- Graph 自动回复只接受未来时间段，`scheduled` 必须同时给起止。引擎侧若只给一端需自行补"现在"。
- Gmail `users.settings.filters` 没有 update:改规则 = 先建新再删旧(失败时旧规则还在)，规则 id 因此变化。转发动作要求地址已在 Gmail 验证，否则服务器报错。
- JMAP `Mailbox/changes` 的状态串在邮件计数变化时也会前进，缓存的文件夹计数要随 `updated` 重新读取。

## 如何应用
改这些驱动的规则、自动回复或文件夹同步前先核对上述限制；新增服务器规则映射同样先查官方文档。

## 证据
Microsoft Learn `messagerule-update`、`messageruleactions`、`messagerulepredicates`、`automaticrepliessetting`;Google `users.settings.filters`、`VacationSettings`;RFC 8621 §2.2。2026-12-03 RulesApi 与 JmapDriver2 子代理按文档实现并用假服务器测试。未核实：`sentToAddresses` 是否覆盖 Cc、共享邮箱委托能否写 `mailboxSettings`。
