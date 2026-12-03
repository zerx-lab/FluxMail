---
id: cargo-shared-target-lock
kind: gotcha
summary: 本机 huacnlee cargo 忽略 CARGO_TARGET_DIR/build-dir,所有检出共用 ~/.cargo/targets 并按单元 flock;多个子代理同时冷编译(如 rustup 更新后)会互锁挂死,需杀掉卡住的 cargo 后串行构建
anchors: [.cargo/config.toml]
verified: 2026-12-03
---

## 结论
- 自定义 cargo 总用 `~/.cargo/targets`,设 `CARGO_TARGET_DIR` 无效,ovnfs 检出之间不隔离构建目录。
- `rustup update nightly` 后多个 cargo 并行冷编译出现死锁:无 rustc 子进程,某个 cargo 停在 `prebuild_lock_exclusive`。

## 如何应用
- 派多个隔离子代理时预期构建会排队;长时间无输出先查 `ps` 有无 rustc 子进程。
- 死锁时杀掉相关 cargo,逐个重跑。不要尝试用 target-dir 绕开(AGENTS.md 也禁止在 config 里设)。

## 证据
2026-12-03 AutocryptRest 子代理遇到并处理;被杀的 nextest 与 CarddavAgent 构建需重跑。
