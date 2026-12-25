---
id: nav-page-opaque-backdrop
kind: gotcha
summary: NSH(0.11.0 仍在)在 macOS/Windows 默认给每个 nav_page(ViewKind::Screen)垫一层窗口色不透明底,会盖住窗口玻璃,可用 content_background(false) 关掉;桌面主窗口表面仍不用 nav_stack/nav_page
anchors: [src/ui/pane.rs, src/ui/splash.rs, tests/mail.rs]
verified: 2026-12-25
ttl_days: 90
---

## 结论
- `nsh-platform-macos` `navigation.rs`:每个加入的 Screen 视图 `ScreenNav::new` 建一个 `backdrop`,层色 `window_color`(浅色 255 白,深色 rgb 30)。`nsh-platform-windows` 同样。`nav_page().content_background(false)`(`ScreenConfig.content_background`,默认 true)可关掉它;关掉后栈下面的内容会透出来,转场时下面的页面也会透出来。
- 结果:窗口 `transparent` + `Backdrop::Sidebar` 都生效,但 nav_page 里的半透明底色叠在不透明白底上,看不到玻璃。

## 如何应用
- 桌面主窗口用 `ui::pane::window_page`:桌面是普通 view 列,非桌面才是 `nav_stack` + `nav_page`(要系统页头与推入页)。桌面工作台(`pages/workbench.rs`)、对话框与命令面板同样不建导航页。
- 新增主窗口表面时走同一函数;`tests/mail.rs` 的 `holds_no_page` 断言桌面主窗口里没有 `ViewKind::Screen`。
- 桌面阅读栏主动使用实色 `card`。检查导航页额外底色时，可用支持透明度的 `splash`，它也经 `window_page` 挂载。
- dock_area 的 `render_panel` 结果会被包进一个 1×1 grid 的 View,返回多子 view 不会被拆进网格。

## 证据
2026-12-01 用户截图:玻璃开启但三栏全不透明;源码 `navigation.rs` 模块文档 "Under the app's content each screen has an opaque backdrop in the window's color"。
NSH 0.11.0 的 `nsh-platform-macos/src/navigation.rs:719-720,758` 仍默认保留该背景。桌面邮件接入引擎后仍走 `desktop_columns`，`tests/mail.rs` 保留 `holds_no_page` 断言。
