---
id: cargo-run-no-assets
kind: gotcha
summary: cargo run 不提供 asset! 文件(macOS 入口的 asset_base 为空)，这类图片只留空位不报错；nsh run 与安装包正常。界面自带的图形用 include_str! 的 SVG(ui::app_mark、provider_badge)
anchors: [src/ui/splash.rs, src/main.rs, assets/icon/mark.svg]
verified: 2026-12-29
---
`asset!("x.png")` 只给出 `asset:/@<包名>/x.png`，文件由 `nsh run` 提供、由 `nsh package` 复制。`cargo run` 走 `src/main.rs`，`AppOptions.asset_base` 默认 `None`，解析不到就空白。
设成 `AssetBase::Directory("assets")` 也不行：路径里带 `@<包名>/` 前缀，与源目录结构不符。
应用：小图形用矢量并编进二进制。应用标志的矢量源是 `assets/icon/mark.svg`，官网 `public/logo.svg` 由 `website/scripts/assets.ts` 从它复制。
证据：2026-12-29 用户截图里 FluxMail 账号行没有图标；nsh-macros 0.11.0 `src/assets.rs` 头注释，nsh-core 0.11.0 `src/image/loader.rs` 的 `AssetBase::Directory(dir) => dir.join(path)`。
