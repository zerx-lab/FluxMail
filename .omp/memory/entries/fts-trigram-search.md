---
id: fts-trigram-search
kind: gotcha
summary: message_search 是 FTS5 trigram 虚拟表。少于 3 个字符用 instr 做字面匹配。加列须重建表及删除触发器。通用文本条件限于 subject、sender、recipients、body。虚拟表由手写迁移管理
anchors: [crates/fluxmail-store-sqlite/src/search.rs, crates/fluxmail-store-sqlite/src/migrate.rs]
verified: 2026-12-12
ttl_days: 90
---

## 结论
- FTS5 trigram 分词器无法匹配少于 3 个字符的查询。`Text::add` 用 `instr(lower(message_search.<列>), ?) > 0` 查找短子串，绑定值只折叠 ASCII 大小写，`%`、`_`、`\` 都按字面匹配。
- SeaORM 不建模虚拟表:`message_search` 及其影子表只靠 `MIGRATIONS` 建,`migrations_produce_the_entity_schema` 排除它们;debug 的 schema sync 也不会建它。
- FTS5 表不能 `ALTER TABLE ADD COLUMN`:加列要新建表、拷行、删旧表、改名,并重建 `messages_search_delete` 触发器(见 `SEARCH_STEP`)。
- 表里有 `attachments`、`media_types` 列后,不带列过滤的 MATCH 会命中附件名;正文文本条件用 `{subject sender recipients body} : "…"`。

## 如何应用
改搜索 schema 时只写迁移步骤,不加实体;改搜索查询时保留短查询分支。

## 证据
`crates/fluxmail-store-sqlite/tests/storage.rs` 的 `short_needles_are_literal_text_not_patterns` 覆盖 ASCII 大小写和字面符号。`crates/fluxmail-store-sqlite/src/migrate/tests.rs` 有重建索引与删除触发器的测试。
