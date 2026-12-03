---
id: fts-trigram-search
kind: gotcha
summary: message_search 是 FTS5 trigram 虚拟表:<3 字符查询返回空,存储层改走转义 % _ \ 的 LIKE;SeaORM schema sync 不认识虚拟表,只能手写迁移并在实体一致性测试中排除
anchors: [crates/fluxmail-store-sqlite/src/search.rs, crates/fluxmail-store-sqlite/src/migrate.rs]
verified: 2026-12-03
ttl_days: 90
---

## 结论
- FTS5 trigram 分词器对短于 3 字符的查询不返回结果;短条件在存储层用 `LIKE` 字面匹配,`%`、`_`、`\` 必须转义。
- SeaORM 不建模虚拟表:`message_search` 及其影子表只靠 `MIGRATIONS` 建,`migrations_produce_the_entity_schema` 排除它们;debug 的 schema sync 也不会建它。

## 如何应用
改搜索 schema 时只写迁移步骤,不加实体;改搜索查询时保留短查询分支。

## 证据
`crates/fluxmail-store-sqlite/tests/storage.rs` 的中文、短查询、字面匹配搜索测试。
