---
id: visual-harness-ios-sim
kind: fact
summary: 手机布局目视检查用 nsh test <x>.test.tsx --target ios 或 android:跑真实系统界面并 app.screenshot 出 PNG;iOS 需 rustup target aarch64-apple-ios-sim;open 不可传 width/height;iOS 系统标签栏按不到,改用 Meta+k 命令面板或 Meta+逗号;iOS 的 app.back() 先走根的 escape,有 on_back_press 监听时即使返回 false 也不再退栈
anchors: [src/pages/mail/phone.rs, src/pages/settings.rs]
verified: 2026-12-23
ttl_days: 120
---

## 结论
- `nsh test file.test.tsx --target ios` 会自己启动本机已有的 iPhone 模拟器,构建 iOS 宿主并跑 TSX 测试;`app.screenshot("/abs/x.png")` 得到整屏内容 PNG(1206×2622,3x)。
- 前置:`rustup target add aarch64-apple-ios-sim`(只装 `aarch64-apple-ios` 不够)。首次宿主构建约 3 分 14 秒,之后增量约 7 秒;一轮 36 张图约 2 分钟。
- 模拟器进程能直接读宿主文件系统:与 macOS harness 相同的 TSX 入口(把 `/tmp/.../fluxmail.sqlite` 复制到 `process.dataDir`)照用,`nsh.json` 的 `fs` 能力同样要临时放开。
- `open(entry, { platform: "ios", colorScheme, locale, storage })`;不要传 `width` / `height`(类型文档:手机目标上会以 `ERR_NSH_TEST_UNSUPPORTED` 拒绝)。
- iOS 的分栏是系统 split view:各栏的文字同时在树里,报错里的 "on screen" 会列出屏外栏的文字;整段正文是一个文本节点,不能按其中一句 `waitFor`。
- `nsh_base` 菜单在手机上是贴底 sheet:按一个菜单项或 `app.keyboard.press("escape")` 关闭;命令面板式对话框没有关闭按钮,同样用 Escape。`app.back()` 只在有系统返回按钮的页上可用。
- iOS 的系统标签栏(`native_tab_bar`)不在 NSH 树里,`role:tab[…]` 按不到:用 `Meta+k` 命令面板(输入框按占位文字找)或 `Meta+,` 换页。
- iOS 根视图的 escape(VoiceOver 双指擦除,`app.back()` 也先走它)只要有 `on_back_press` 监听就算已处理,监听返回 `false` 时日志是 `Back does not apply to view 1`,页面不退。只在自己要关东西时才挂监听(2026-12-23 设置分区因此退不回)。
- Liquid Glass 的 `glass_tint_color` 不等于不透明度,调高也压不住底下的文字;整屏高的面板要在玻璃上再铺一层半透明底色。

## 如何应用
- 改触屏尺寸、sheet、导航页头等手机表面后,在模拟器上截 light / dark 一轮再下结论;Headless(`Os::Android` + `Idiom::Phone`)只给布局框,看不出观感。
- `--target android` 在本机可用(2026-12-23),同一份 TSX 直接换目标,两个平台都要看。
- 一步失败后浮层常常还开着,后面的步骤会连带失败:每步用 try 包住,先看第一条失败。
- 文件一次性,检查完删除,不入库。

## 证据
- 2026-12-10 UI 第三轮:首跑前补装 target 后通过;据截图修了触控目标、菜单 sheet 样式、列表页头重复标题、写信全屏、附件卡片等宽、远程内容横幅溢出。
