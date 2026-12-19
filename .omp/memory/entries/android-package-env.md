---
id: android-package-env
kind: gotcha
summary: 本机 Android 默认打包缺 armv7-linux-androideabi target;nsh 自动选最新 NDK 并覆盖 CC_*,装坏的 NDK 须移出 sdk/ndk
anchors: [nsh.json, crates/fluxmail-net/Cargo.toml]
verified: 2026-12-19
ttl_days: 90
---

## 结论
本机默认 ABI 含 `armeabi-v7a`，但未安装 `armv7-linux-androideabi`。nsh 自动取 `~/Library/Android/sdk/ndk/` 下最新版本，并用它设置 `CC_aarch64_linux_android`，手设的 `CC_*` 会被覆盖。

## 原因
NDK 30.0.16248370 装得不完整(缺整个 `toolchains/llvm/prebuilt/`),`ring` 报 cc-rs `ToolNotFound`(aarch64-linux-android26-clang)。2026-12-19 已移到 `sdk/ndk-broken-30.0.16248370`;剩下的 30.0.16138531 与 28.2.13676358 均完整。

## 如何应用
`ring` 报 `ToolNotFound` 时先查最新 NDK 目录是否完整，不完整就移出 `sdk/ndk/` 或经 sdkmanager 重装，不要靠环境变量。`nsh run` 没有 `--abi`(只有 `nsh package` 有),设备用 `--device <adb 序列号>`。

## 证据
2026-12-01 打包报 E0463 `can't find crate for core`(armv7);2026-12-19 `nsh run --target android` 在设置 `CC_aarch64_linux_android` 后仍指向 30.0.16248370。
