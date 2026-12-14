---
id: seaorm-sync-storage
kind: decision
summary: 存储选 sea-orm-sync 而非 async sea-orm(Storage 同步、跑在引擎线程);坑:连接 !Send、读不了 u64、STRICT 表 u16/bool 需显式 column_type、schema sync 不发现类型漂移
anchors: [crates/fluxmail-store-sqlite/Cargo.toml, crates/fluxmail-store-sqlite/src/migrate.rs, crates/fluxmail-store-sqlite/src/worker.rs, crates/fluxmail-store-sqlite/src/entity]
verified: 2026-12-14
ttl_days: 180
---

## 结论
用户要求数据库操作用 SeaORM,开发模式自动同步表结构,生产安全可靠。选 `sea-orm-sync` 2.0.4(官方同步版,rusqlite 驱动):`Storage` trait 是同步的、跑在引擎工作线程,async `sea-orm` 需要运行时。没有同步版 `sea-orm-migration`,所以迁移是自写的 `migrate.rs`(机制见 `AGENTS.md`)。

## 坑
- `DatabaseConnection` 是 `!Send`(metric 回调是 `Arc<dyn Fn>`),而 `Storage: Send` 且禁 unsafe:连接放在专属线程,调用以 job 传过去(`worker.rs`)。
- `sea-query-rusqlite` 钉死 rusqlite 0.38;升级 sea-orm-sync 时工作区 rusqlite 跟着改。
- rusqlite 驱动读不了 `u64`:HIGHESTMODSEQ 存 `i64`,`try_from` 转换。
- schema sync 只增、只比较存在性,不发现类型漂移;STRICT 表上 `u16` 列会生成 `smallint` 报错,`bool` 会生成 BOOLEAN 与迁移的 INTEGER 不符,两者实体字段都需显式 `column_type = "Integer"`。
- 实体改了但漏写迁移:`migrations_produce_the_entity_schema` 与结构对比测试会失败,这是 release 安全的保障,别删。
- 带 `WHERE` 的唯一部分索引在实体里表达不了，结构对比测试会把它报成"被删除"。改用实体声明的可空复合唯一键，SQLite 允许多个 NULL(`identities_by_remote`)。
- SeaORM 的 `contains()` 生成 `LIKE` 但不转义 `%` `_`;字面子串匹配用 `instr`(`contacts.rs`)。
- `sea-schema-sync` 0.18.1 发现 SQLite 表达式索引时，索引列名为 NULL 会在 `rusqlite_types/real.rs` 报 `InvalidType: actual: Null`，导致开发库打开失败。要索引 JSON 字段时，先建具名虚拟生成列再给该列加索引。

## 证据
2026-12-01 SeaOrmStore 子代理实现与测试(44 项,debug/release 均通过)。
