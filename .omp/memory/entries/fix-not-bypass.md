---
id: fix-not-bypass
kind: preference
summary: 行为正常与协议正确优先；发现错误(含 lint 与测试本身的错)就改对，不加豁免、不降级门禁、不绕过
anchors: [Cargo.toml, clippy.toml]
verified: 2026-12-22
---
用户在被问到如何处理 `cargo lint` 的存量报错时明确：应保证功能正常且协议正确，有影响就把错的改对，而不是绕过。

应用：
- lint 报错改代码或测试本身，不加 `#[expect]`，不改 lint 级别；`AGENTS.md` 的例外写法只留给确实无法改写的情况。
- 与协议或服务商文档不符的行为按规范修，不用特判或静默跳过掩盖。
- 测试里写死的错误行为改成正确行为，恒真断言改对或删除。
