---
id: clippy-test-allowances
kind: gotcha
summary: clippy.toml 的测试豁免只覆盖 #[test] 函数与 #[cfg(test)] 项;集成测试文件需首行 #![cfg(test)],否则辅助函数里的 unwrap 被 deny
anchors: [clippy.toml, Cargo.toml]
verified: 2026-12-01
ttl_days: 90
---

## 结论
- `allow-unwrap-in-tests` 等只认 `#[test]` 函数体和带 `#[cfg(test)]` 的祖先项。
- `tests/*.rs` 是独立 crate,里面不带 `#[test]` 的辅助函数(如构造测试数据的 `fn new_account(..)`)不算测试代码,`unwrap()` 会触发 `clippy::unwrap_used` 报错。
- 解决:文件首行 `#![cfg(test)]`(附一行注释说明原因),整个文件即被视为测试代码。

## 原因
工作区 lint 把 `unwrap_used` 等设为 deny,`cargo lint` 带 `-D warnings`;集成测试同样被检查。

## 证据
2026-12-01 在 `crates/fluxmail-store-sqlite/tests/storage.rs` 复现:无 `#![cfg(test)]` 时辅助函数报 `used unwrap() on a Result value`,加上后 `cargo clippy --all-targets -D warnings` 通过。
