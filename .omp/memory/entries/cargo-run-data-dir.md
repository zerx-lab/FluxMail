---
id: cargo-run-data-dir
kind: gotcha
summary: macOS 上 cargo run(直接跑 target/debug 二进制)的数据目录是 ~/Library/Application Support/default,不是 com.example.fluxmail;后者是 nsh run 的
anchors: [src/main.rs]
verified: 2026-12-07
---

## 结论
- 直接运行 `target/debug/nsh-app-fluxmail` 时 NSH engine 的 `app_dir_name` 退回 `default`:SQLite 缓存与 `storage.json`(偏好、列宽、窗口位置)都在 `~/Library/Application Support/default/`。
- `~/Library/Application Support/com.example.fluxmail/` 是 `nsh run` 用的,改它对 `cargo run` 无效。
- `fluxmail.preferences` 的 `language` 取值是 `system` / `english` / `simplifiedChinese`;写错整份偏好回退默认(日志 WARN)。

## 如何应用
截图或手动调试前预置偏好、种子数据时写 `default` 目录;先确认该目录不是用户在用的数据再覆盖。

## 证据
2026-12-07 UI 重构截图:改 `default/storage.json` 立即生效,改 `com.example.fluxmail/storage.json` 无效。
