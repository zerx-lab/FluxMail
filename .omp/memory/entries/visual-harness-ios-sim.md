---
id: visual-harness-ios-sim
kind: fact
summary: 手机布局目视检查用 nsh test <x>.test.tsx --target ios:在 iOS 模拟器上跑真实 UIKit 并 app.screenshot 出 PNG;需 rustup target aarch64-apple-ios-sim(首次宿主构建约 3 分钟);模拟器能读宿主 /tmp 种子库;open 不可传 width/height;菜单是贴底 sheet,靠选项或 Escape 关闭
anchors: []
verified: 2026-12-10
ttl_days: 120
---

## 结论
- `nsh test file.test.tsx --target ios` 会自己启动本机已有的 iPhone 模拟器,构建 iOS 宿主并跑 TSX 测试;`app.screenshot("/abs/x.png")` 得到整屏内容 PNG(1206×2622,3x)。
- 前置:`rustup target add aarch64-apple-ios-sim`(只装 `aarch64-apple-ios` 不够)。首次宿主构建约 3 分 14 秒,之后增量约 7 秒;一轮 36 张图约 2 分钟。
- 模拟器进程能直接读宿主文件系统:与 macOS harness 相同的 TSX 入口(把 `/tmp/.../fluxmail.sqlite` 复制到 `process.dataDir`)照用,`nsh.json` 的 `fs` 能力同样要临时放开。
- `open(entry, { platform: "ios", colorScheme, locale, storage })`;不要传 `width` / `height`(类型文档:手机目标上会以 `ERR_NSH_TEST_UNSUPPORTED` 拒绝)。
- iOS 的分栏是系统 split view:各栏的文字同时在树里,报错里的 "on screen" 会列出屏外栏的文字;整段正文是一个文本节点,不能按其中一句 `waitFor`。
- `nsh_base` 菜单在手机上是贴底 sheet:按一个菜单项或 `app.keyboard.press("escape")` 关闭;命令面板式对话框没有关闭按钮,同样用 Escape。`app.back()` 只在有系统返回按钮的页上可用。

## 如何应用
- 改触屏尺寸、sheet、导航页头等手机表面后,在模拟器上截 light / dark 一轮再下结论;Headless(`Os::Android` + `Idiom::Phone`)只给布局框,看不出观感。
- 本机没有 Android AVD:以 iOS 模拟器代看手机布局,Android 专属差异(48dp、系统返回)仍靠 Headless。
- 一步失败后浮层常常还开着,后面的步骤会连带失败:每步用 try 包住,先看第一条失败。
- 文件一次性,检查完删除,不入库。

## 证据
- 2026-12-10 UI 第三轮:首跑前补装 target 后通过;据截图修了触控目标、菜单 sheet 样式、列表页头重复标题、写信全屏、附件卡片等宽、远程内容横幅溢出。
