---
id: web-engine-boundary
kind: decision
summary: 引擎永不编译到 wasm;Web = wasm UI + 经 fluxmail-proto 协议连远程后端,多租户只存在于未来的服务端 crate
anchors: [crates/fluxmail-proto, src/backend]
verified: 2026-12-01
ttl_days: 180
---

## 结论
- `fluxmail-engine`、`fluxmail-store-sqlite` 只在原生目标编译,永不进 wasm32。
- Web 端 = wasm 的 UI + 一个远程 `Backend`,用 `fluxmail-proto` 的 `Query`/`Command`/`Event`/`Response` 经 WebSocket 与服务端通信。
- 多租户(账户隔离、鉴权)只属于未来的服务端 crate,不进 proto、不进引擎。

## 原因
浏览器无法直连 IMAP/SMTP,存储也不同;让引擎保持原生专用,就不必把传输/存储都抽象成能进 wasm 的形态。UI 只认协议层 `Backend`,换后端不改 UI。

## 如何应用
- 协议类型放 `fluxmail-proto`,且保持可编译到 wasm32(不依赖线程、socket、文件系统)。
- UI 只经 `src/backend` 的 `Backend` 访问数据,不直接依赖引擎类型。
- 新增面向 Web/云端的代码前先确认没有把引擎依赖带进 wasm 目标。

## 证据
`Cargo.toml`:引擎与 sqlite 存储在 `cfg(not(target_arch = "wasm32"))` 依赖表下;`crates/fluxmail-proto/Cargo.toml` 注释「Compiles for every target, wasm32 included」。
