---
id: nsh-webview-blob-and-tree-gotchas
kind: gotcha
summary: NSH 0.9.0 WebView 在 macOS 下 scrollable(false) 会拦截双轴滚轮；Android(0.10.1)上从 scrollable(false) WebView 起拖不滚外层 Scroll(nsh#6837，main 已修);正文缩放：触屏 WebView 不可宽于栏宽，用 transform 不用 CSS zoom，Windows 捏合要听 on_wheel+on_pinch_start;主帧拒绝 blob:null 和非 HTTP(S) base_url；Tree 自带滚动，需 render_item 画缩进与箭头；点 WebView 正文时外层祖先的按下/聚焦监听能收到
anchors: [src/ui/attachment_viewer.rs, src/ui/reader.rs, src/pages/mail_list/split.rs]
verified: 2026-12-23
ttl_days: 90
---

## 结论
1. `nsh-core` 的 `Access::allows_webview` 只放行 `about:blank` 与 `capabilities.webview.hosts` 匹配的 `http`/`https`，显式拒绝 `blob:null/...` 透明源，也拒绝自定义 scheme 作为主帧 `base_url`（在加载 `nsh.json` 权限的真实桌面端会触发 `didFail`/access-denied `on_error`）；而 `navigation_allowed` 对子帧 `!main` 直接放行。因此 `web_view_html` 渲染 PDF 须传 `base_url = None`（主帧为 `about:blank`）并静态写 `<iframe src="fluxmail-att://pdf/document.pdf">` + `.url_scheme("fluxmail-att", ...)` + `.java_script_enabled(false)`。
2. `nsh-base` 的 `tree()` 在非终端 GUI 下若省略 `render_item`，只渲染裸 `text(label)`（无 `entry.depth` 缩进、无折叠箭头），且内部已含 `scroll()` 不可再在外层包 `scroll()`。
3. macOS 的 `nsh-platform-macos-0.9.0/src/native.rs::passes_wheel` 在 `scrollable(false)` 时让滚轮和触控板事件绕过整个 WKWebView，CSS `overflow-x:auto` 不能恢复横向手势。嵌在纵向阅读栏的超宽内容应让原生横向 `scroll()` 接手。
4. NSH 0.10.1 macOS：点 WKWebView 正文，外层祖先的 `on_touch` / `ElementRef::on_focus_in` 已能感知(分屏窗格聚焦线随之切换)。不要再往 `READER_BRIDGE_JS` 注入按下消息做同一件事；读平台源码推断“点击不经 NSH”是错的。
5. NSH 0.10.1 Android:`WebBox.attach` 每次按下都 `requestDisallowInterceptTouchEvent(true)`,不看 `scrollable`。阅读页正文(`scrollable(false)`、按内容撑高)上起拖，外层 `reader-scroll` 不动，只能从信头拖。iOS 正常。上游 longbridge/nsh#6837 已在 main 修复，等发版(0.10.1 之后)升级即可，app 不做绕过；升级后删掉本条。修复后页内能横向滚动的手势仍归页面。
6. 正文缩放(`reader_bridge`)：触屏的 WebView 始终与栏同宽，放大后由页内 `#fluxmail-pan` 横移(曾把 WebView 撑宽，截图里 Android 正文约放大到 1.4 倍，原因是推断)。缩放用 `transform`：CSS `zoom` 会重新折行，且 Android WebView 有最小字号。引擎把子元素变换前的尺寸也算进可滚动范围，须用 `#fluxmail-box` 定宽。
7. 桌面 WebView 会随放大变宽，正文里依赖视口的长度(`vh`/`vw`)和 `@media` 宽度会反馈成循环：清洗器去掉前者，桥接脚本把后者固定按栏宽判断。
8. Windows/Linux 的 `scrollable(false)` 页面收不到滚轮。Windows 把触控板捏合报成 Ctrl+滚轮：外层 `on_wheel` 只旁听，内层还要挂 `on_pinch_start` 才不会同时滚动；`on_pinch` 只有 macOS/Linux 触发。

## 如何应用
- WebView 加载自定义二进制文档（PDF 等）：`web_view_html(shell, None)` + 静态 `<iframe src="scheme://host/file">` + `.url_scheme("scheme", ...)` + `.java_script_enabled(false)`。
- 使用 `nsh_base::tree()`：直接给 `tree()` 设固定高度，提供 `render_item` 按 `entry.depth` 缩进并用 `item_class("group ...")` + `.app_class("group-aria-expanded:rotate-90")` 驱动折叠箭头。

## 证据
- `nsh-core-0.9.0/src/access.rs:2612-2628`、`nsh-platform-macos-0.9.0/src/native.rs:2285-2301`、`nsh-base-0.9.0/src/tree.rs:1080-1176`。
- 2026-12-10 实测修复 PDF 白屏与 XML 结构树无缩进/箭头问题。
- 2026-12-19 用户实测：分屏窗格仅挂 `on_touch` + `on_focus_in`(无桥接脚本)时，点正文即切换聚焦。
- 2026-12-19 `nsh test --target android`(API 26 模拟器)最小复现：从 WebView 起拖外层 Scroll 不动，去掉中间横向 Scroll 仍不动；`--target ios` 同测通过。
