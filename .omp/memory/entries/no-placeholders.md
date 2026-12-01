---
id: no-placeholders
kind: preference
summary: 用户拒绝 TODO、占位模块和「预留」crate;只写真实、被使用、有测试的代码
anchors: []
verified: 2026-12-01
ttl_days: 365
---

## 结论
不写 `todo!()`、TODO 注释、桩/占位模块、为「以后」预留的空 crate。每个新增物都必须真实、被调用、有测试。

## 原因
用户明确的硬性要求(2026-12-01 架构讨论):未实现的 Web/云端部分只靠分层让位,不靠空壳占位。

## 如何应用
范围里没有的功能就不建对应文件。需要为未来留口子时,靠接口设计(如协议层 `Backend`),不靠占位实现。clippy 也已 deny `todo`/`unimplemented`。

## 证据
用户在 2026-12-01 会话中的明确指示;根 `Cargo.toml` `[workspace.lints.clippy]` 中 `todo`/`unimplemented` 为 deny。
