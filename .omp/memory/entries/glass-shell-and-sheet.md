---
id: glass-shell-and-sheet
kind: preference
summary: 用户嫌整窗铺玻璃发灰不好看；桌面玻璃只作外壳(标题栏、活动栏、侧栏共用一层底色、无分隔线)，列表与阅读栏放在一张实色圆角卡片里；macOS 窗口底用侧栏材质，不用 Liquid Glass
anchors: [src/ui/appearance.rs, src/ui/pane.rs, src/ui/columns.rs, src/pages/workbench.rs]
verified: 2026-12-25
---

- 结论:玻璃只给外壳和浮层，读的内容放实色 `ui::sheet`。外壳只在 `workbench-shell` 刷一次底色，里面的栏不再刷色或画线。
- 原因:用户看过 macOS 截图(浅色、不透明度 82%)后说不好看。截图里外壳和列表约为 (222,223,227),旁边阅读栏是纯白，整窗像灰泥。
- 由采样反推，Liquid Glass 作窗口底时透上来的颜色约为 103 的灰:它在透明窗口下不提亮，桌面多深就多深。
- 应用:新增桌面页面时，有侧栏的走 `desktop_shell` / `nav_columns`,没有侧栏的在 `workbench::body` 里包 `ui::sheet`。
