---
id: android-package-env
kind: gotcha
summary: 本机 nsh package --target android 跑不通:缺 armv7-linux-androideabi target,NDK 30 缺 darwin-x86_64 的 aarch64-linux-android26-clang;ring 交叉检查需 CC_aarch64_linux_android 指向 NDK 28 clang
anchors: [nsh.json, crates/fluxmail-imap/Cargo.toml]
verified: 2026-12-01
ttl_days: 90
---

## 结论
本机 `nsh package --target android` 会失败,原因是环境,不是工程本身。默认 ABI 含 `armeabi-v7a`,但没装 `armv7-linux-androideabi`。改用 `--abi arm64-v8a` 后,cc-rs 又找不到 `~/Library/Android/sdk/ndk/30.0.16248370/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android26-clang`。

## 原因
本机 rustup 只装了 `aarch64-linux-android`;NDK 30 的目录里没有 cc-rs 要找的 darwin-x86_64 clang。

## 如何应用
需要验证 Android 包(图标、manifest 等)时,先 `rustup target add armv7-linux-androideabi`,并修好或换掉 NDK;否则直接在回复里说明 Android 包未验证,不要反复重试。
`cargo check --target aarch64-linux-android` 编到 `ring`(fluxmail-imap / autoconfig / ureq)时同样找不到 clang:设 `CC_aarch64_linux_android` 与 `AR_aarch64_linux_android` 指向 `~/Library/Android/sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/darwin-x86_64/bin/` 下的 clang / llvm-ar 即可通过。

## 证据
2026-12-01 配置图标时两次打包的报错:E0463 `can't find crate for core`(armv7);cc-rs `ToolNotFound`(aarch64-linux-android26-clang)。
