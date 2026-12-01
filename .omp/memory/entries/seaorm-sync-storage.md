---
id: seaorm-sync-storage
kind: decision
summary: 存储用 sea-orm-sync(非 async sea-orm):debug 迁移后跑 schema sync,release 只跑只增 MIGRATIONS;连接 !Send 需专属线程;rusqlite 版本跟随它;不能读 u64;STRICT 表实体需显式 column_type
anchors: [crates/fluxmail-store-sqlite/Cargo.toml, crates/fluxmail-store-sqlite/src/migrate.rs, crates/fluxmail-store-sqlite/src/worker.rs, crates/fluxmail-store-sqlite/src/entity, Cargo.toml]
verified: 2026-12-01
ttl_days: 180
---

## 结论
用户要求数据库操作用 SeaORM,开发模式自动同步表结构,生产安全可靠。选 `sea-orm-sync` 2.0.4(官方同步版,rusqlite 驱动):`Storage` trait 是同步的、跑在引擎工作线程,async `sea-orm` 需要运行时。没有同步版 `sea-orm-migration`,迁移是自写的 `migrate.rs`(`PRAGMA user_version`,每步一个事务,迁移前 `quick_check` + `VACUUM INTO` 备份,拒绝更新版本)。

## 坑
- `DatabaseConnection` 是 `!Send`(metric 回调是 `Arc<dyn Fn>`),而 `Storage: Send` 且禁 unsafe:连接放在专属 `fluxmail-sqlite` 线程,调用以 job 传过去(`worker.rs`)。
- `sea-query-rusqlite` 钉死 rusqlite 0.38;两份 `libsqlite3-sys` 不能共存(`links = sqlite3`),工作区 rusqlite 必须跟随,保持 `bundled`。
- rusqlite 驱动读不了 `u64`:HIGHESTMODSEQ 存 `i64`,`try_from` 转换。
- schema sync 只增、只比较存在性,不发现类型漂移;STRICT 表上 `u16` 列会生成 `smallint` 报错,实体字段需显式 `column_type = "Integer"`。
- 实体改了但漏写迁移:`migrations_produce_the_entity_schema` 与结构对比测试会失败,这是 release 安全的保障,别删。

## 证据
2026-12-01 SeaOrmStore 子代理实现与测试(44 项,debug/release 均通过)。
