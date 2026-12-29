---
id: cargo-gc-race-warning
kind: gotcha
summary: 构建后出现 failed to clean the build directory … No such file or directory 是 huacnlee cargo 0.103.0-6 两个进程同时自动清理 shared-deps 的竞态,只是警告,构建结果有效,不用改项目也不用清缓存
anchors: []
verified: 2026-12-29
---

## 结论
- 每次构建成功后 cargo 会清理 `~/.cargo/targets/shared-deps`(默认每小时至多一次)。两个项目的构建几乎同时结束时,双方拿到同一份待删列表,后删的一方遇到目录已不存在便报错。
- 源码 `build_dir_gc.rs` 的 `remove_with_file` 取得锁后不复查目录是否还在;`run` 把错误降为警告,不影响退出码。该轮剩余清理跳过,下次构建补上。
- cargoq 允许多个 cargo 并行,不能避免这个竞态。

## 如何应用
- 看到它先确认 cargo 退出码(`~/.local/state/cargoq/history.jsonl` 的 `code`),为 0 就忽略。
- 不要为此设 `build.gc.frequency = "never"`:共享缓存会失去 50 GiB 上限。
- 根治要改上游 huacnlee/cargo。

## 证据
2026-12-29 17:36:FluxMail 构建退出码 0;shared-deps 的 `.cargo-gc-last` 为 17:36:24,FluxMail 自己的为 17:36:28,同时有 FluxDown 与 pr-1466 的 cargo 在跑;报错目录事后确已不存在。
