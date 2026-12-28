---
id: webview-swallows-system-keys
kind: gotcha
summary: macOS 上 WKWebView 聚焦时先吃掉 Command 组合键，页面不处理才由 WebKit 重发给菜单；Cmd+Q/H/M 等系统键 NSH 键表绑不了，阅读栏由 reader_bridge 在页面 keydown 里 preventDefault 后发 menu 消息，走 perform_menu_role
anchors: [src/mail_security.rs, src/ui/reader.rs, src/pages/mail_reader.rs]
verified: 2026-12-28
ttl_days: 90
---

## 结论
- AppKit 先问 key window 的视图再问菜单；聚焦的 WKWebView 对 `performKeyEquivalent:` 先返回 YES，把键发给页面，页面没处理才重发。用户报告阅读栏聚焦时 Cmd+Q 不退出。
- NSH 键表拒绝绑定 Cmd+Q、Cmd+H、Option+Cmd+H、Cmd+M、Ctrl+Cmd+F(`Keystroke::reserved`)，`unsafe_code = forbid` 也装不了 NSEvent 监视器，所以在页面脚本里接。
- 页面 `preventDefault` 后 WebKit 不再重发，不会执行两次。复制、全选等不拦。

## 如何应用
- 附件预览的 WebView 关了 JavaScript，没有这层处理。
- Headless 忽略 `PerformMenuRole`，测不到退出。可用 Swift 小程序(激活策略 `.prohibited`，不显示窗口)加载 `READER_BRIDGE_JS`，在 `sendEvent` 里按“先窗口后菜单”派发合成按键。

## 证据
- 2026-12-28 上述小程序验证五个键各触发一次、Cmd+C/Cmd+A 仍到菜单。
- 未查明：合成按键下 WebKit 的重发是成功的，真实应用里重发为何没到菜单没有定位;wry 对子视图 WebView 有同类处理(tauri-apps/tauri#9426)。
