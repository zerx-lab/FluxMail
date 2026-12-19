---
id: stable-rust-release-build
kind: gotcha
summary: 本机默认工具链是 nightly,发布 CI(macos-release.yml)用 stable;nightly 借用检查放行的写法(如 if let Some(x) = &mut self.f { return Ok(x) } 后再 insert)在 stable 报 E0499,改动后用 cargo +stable check 复核
anchors: [.github/workflows/macos-release.yml, crates/fluxmail-engine/src/engine/outgoing/relay.rs]
verified: 2026-12-19
---
结论:仓库无 rust-toolchain 文件,本机 `rustup` 默认 nightly,CI 用 `dtolnay/rust-toolchain@stable`。只在 nightly 通过的代码会让发布构建失败。

原因:nightly 的借用检查接受“条件返回 `&mut` 后再修改同一字段”(NLL problem case #3),stable 1.100 仍拒绝。首次发布运行即在 `relay.rs` 的 `Relay::open` 报 E0499。

如何应用:
- 动到返回 `&mut` 的缓存/懒初始化写法时，用 `take()` 后 `insert()` 之类 stable 可编译的形式。
- 发布前跑 `cargo +stable check --workspace --all-targets`。

证据:Actions 运行 50490208168 失败日志;修复后 stable 全工作区 check 通过。
