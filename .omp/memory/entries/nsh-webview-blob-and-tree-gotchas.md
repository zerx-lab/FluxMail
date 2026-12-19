---
id: nsh-webview-blob-and-tree-gotchas
kind: gotcha
summary: NSH 0.9.0 WebView 在 macOS 下 scrollable(false) 会拦截双轴滚轮；主帧拒绝 blob:null 和非 HTTP(S) base_url；Tree 自带滚动，需 render_item 画缩进与箭头；点 WebView 正文时外层祖先的按下/聚焦监听能收到
anchors: [src/ui/attachment_viewer.rs, src/ui/reader.rs, src/pages/mail_list/split.rs]
verified: 2026-12-19
ttl_days: 90
---

## 结论
1. `nsh-core` 的 `Access::allows_webview` 只放行 `about:blank` 与 `capabilities.webview.hosts` 匹配的 `http`/`https`，显式拒绝 `blob:null/...` 透明源，也拒绝自定义 scheme 作为主帧 `base_url`（在加载 `nsh.json` 权限的真实桌面端会触发 `didFail`/access-denied `on_error`）；而 `navigation_allowed` 对子帧 `!main` 直接放行。因此 `web_view_html` 渲染 PDF 须传 `base_url = None`（主帧为 `about:blank`）并静态写 `<iframe src="fluxmail-att://pdf/document.pdf">` + `.url_scheme("fluxmail-att", ...)` + `.java_script_enabled(false)`。
2. `nsh-base` 的 `tree()` 在非终端 GUI 下若省略 `render_item`，只渲染裸 `text(label)`（无 `entry.depth` 缩进、无折叠箭头），且内部已含 `scroll()` 不可再在外层包 `scroll()`。
3. macOS 的 `nsh-platform-macos-0.9.0/src/native.rs::passes_wheel` 在 `scrollable(false)` 时让滚轮和触控板事件绕过整个 WKWebView，CSS `overflow-x:auto` 不能恢复横向手势。嵌在纵向阅读栏的超宽内容应让原生横向 `scroll()` 接手。
4. NSH 0.10.1 macOS：点 WKWebView 正文，外层祖先的 `on_touch` / `ElementRef::on_focus_in` 已能感知(分屏窗格聚焦线随之切换)。不要再往 `READER_BRIDGE_JS` 注入按下消息做同一件事；读平台源码推断“点击不经 NSH”是错的。

## 如何应用
- WebView 加载自定义二进制文档（PDF 等）：`web_view_html(shell, None)` + 静态 `<iframe src="scheme://host/file">` + `.url_scheme("scheme", ...)` + `.java_script_enabled(false)`。
- 使用 `nsh_base::tree()`：直接给 `tree()` 设固定高度，提供 `render_item` 按 `entry.depth` 缩进并用 `item_class("group ...")` + `.app_class("group-aria-expanded:rotate-90")` 驱动折叠箭头。

## 证据
- `nsh-core-0.9.0/src/access.rs:2612-2628`、`nsh-platform-macos-0.9.0/src/native.rs:2285-2301`、`nsh-base-0.9.0/src/tree.rs:1080-1176`。
- 2026-12-10 实测修复 PDF 白屏与 XML 结构树无缩进/箭头问题。
- 2026-12-19 用户实测：分屏窗格仅挂 `on_touch` + `on_focus_in`(无桥接脚本)时，点正文即切换聚焦。
