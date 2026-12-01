---
description: SQLite 实体字段变更时核对发布迁移
scope: ["tool:edit", "tool:write"]
globs: ["**/crates/fluxmail-store-sqlite/src/entity/**/*.rs"]
condition: '(?m)^\s*pub\s+\w+\s*:'
interruptMode: never
---
若字段改变了数据库结构，在 `MIGRATIONS` 末尾追加迁移，并用临时库运行 `migrations_produce_the_entity_schema`。若同一补丁已覆盖迁移，或字段只改了 Rust 表示，无需新增迁移。
