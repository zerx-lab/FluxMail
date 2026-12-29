---
id: graph-delta-no-expand
kind: gotcha
summary: Graph 的 messages/delta 带 $expand=singleValueExtendedProperties 必回 400(Value cannot be null, Parameter 'initialState')，普通列表和单封读取可以；大小、已回复/转发、会话头须另用 $batch 补取
anchors: [crates/fluxmail-graph/src/wire.rs, crates/fluxmail-graph/src/sync.rs, crates/fluxmail-graph/src/fake.rs]
verified: 2026-12-29
---

## 结论
- `mailFolders/{id}/messages/delta` 展开扩展属性时 Graph 回 400 `Parsing OData Select and Expand failed: Value cannot be null. (Parameter 'initialState')`，整个账户收不到邮件，但文件夹未读数照常显示。微软文档写 delta 支持 `$expand`，不适用于扩展属性。
- 同样的 `$expand` 用在 `/messages` 列表、`/messages/{id}` 上正常。
- 附件列表的 `$select` 写 `contentId` 同样必回 400(基类 `attachment` 没有这个属性)，要写 `microsoft.graph.fileAttachment/contentId`。

## 如何应用
- delta 只用 `delta_options()`；扩展属性和邮件头由 `complete()` 用 `detail_options()` 成批补取。单封补取失败时保留 delta 给出的邮件，不得当作已删除，也不得卡住文件夹。
- `fake.rs` 对这种 delta 同样回 400，不要放宽。假服务器只能证明客户端自洽，新的 Graph 查询形式要用真实账户验证。

## 证据
2026-12-29 用户的 outlook.com 账户同步报此错；[Microsoft Q&A 2084527](https://learn.microsoft.com/en-us/answers/questions/2084527/how-to-expand-singlevalueextendedproperties-on-mes)、[msgraph-sdk-dotnet#2678](https://github.com/microsoftgraph/msgraph-sdk-dotnet/issues/2678)。
