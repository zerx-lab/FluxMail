---
id: relay-borrow-nightly
kind: gotcha
summary: Relay::open 在 rustc 1.100.1 stable 触发 E0499，本机默认 1.102.0-nightly 可编译，切工具链后注意还原 RUSTUP_TOOLCHAIN
anchors: [crates/fluxmail-engine/src/engine/outgoing/relay.rs]
verified: 2026-12-14
---

`Relay::open` 命中缓存时返回 `&mut Kept`，否则在同一个 `Option` 上 `insert`。
本机 stable 1.100.1 在第二次可变借用处报错，默认 nightly (cb1dc3302) 编译通过。
验证引擎或应用前先核对 `rustc --version`。只给单次命令切工具链，避免污染后续测试。
