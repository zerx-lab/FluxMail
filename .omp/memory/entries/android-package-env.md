---
id: android-package-env
kind: gotcha
summary: 本机 Android 默认打包缺 armv7-linux-androideabi target。arm64 编译需按 NDK 完整版本核对 clang 路径
anchors: [nsh.json, crates/fluxmail-net/Cargo.toml]
verified: 2026-12-03
ttl_days: 90
---

## 结论
本机默认 ABI 含 `armeabi-v7a`，但未安装 `armv7-linux-androideabi`。

## 原因
已安装的 Android Rust target 只有 `aarch64-linux-android`。NDK 30.0.16248370 曾缺少 cc-rs 查找的 clang，30.0.16138531 和 28.2.13676358 则有可执行的 `darwin-x86_64/bin/aarch64-linux-android26-clang`。

## 如何应用
默认打包先补 `armv7-linux-androideabi`。仅验证 arm64 时使用 `--abi arm64-v8a`。若 `ring` 报 `ToolNotFound`，已验证的配置是将 `CC_aarch64_linux_android` 和 `AR_aarch64_linux_android` 分别指向 NDK 28.2.13676358 的 clang 和 llvm-ar。

## 证据
2026-12-01 配置图标时两次打包的报错:E0463 `can't find crate for core`(armv7);cc-rs `ToolNotFound`(aarch64-linux-android26-clang)。
