---
id: split-view-no-widths
kind: gotcha
summary: NSH split_view 可用 sidebar_width/content_width 设 min/ideal/max,但不报告用户拖动后的宽度;桌面仍用受控 dock_area 保存和恢复列宽,用 window().restore_bounds(true) 恢复窗口位置;用户嫌切标签抖动:各标签共用侧栏宽度与收起状态并保持挂载,隐藏标签的 on_layout 会报零尺寸,存尺寸须经 while_laid_out
anchors: [src/ui/columns.rs, src/ui/layout.rs, src/store/columns.rs, src/pages/workbench.rs, src/lib.rs]
verified: 2026-12-26
ttl_days: 90
---

## 结论
- `split_view` 在 iOS / Mac Catalyst 上由系统分栏;其他平台内部是 dock area,起始宽度默认 200/320。`sidebar_width`、`content_width` 可设 `min`/`ideal`/`max`,但对外事件只有 `ColumnVisibilityChange`,拿不到用户拖动后的宽度,因此无法靠它持久化列宽。
- 桌面用独立持久裁剪壳(`ElementRef::animate_layout` + `resize_handle`)承载侧边栏以实现收起/展开双向宽度缓动，列表与阅读栏用受控 `dock_area` 恢复列宽；收起侧栏时保留上次展开的宽度。窗口最小宽度为 900pt。
- 窗口大小/位置/模式:`window().restore_bounds(true)`,NSH 存在 storage 键 `nsh.window:<id>`。
- 用户要求(2026-12-26):有侧栏的标签都能调宽和收起，来回切换不得抖动。邮件、日历、联系人、设置共用一个宽度和一个收起状态；标题栏开关不显示时仍占位。
- `display: none` 的子树按零尺寸布局并照常触发 `on_layout`。把宽度存进 signal 会让切回的第一帧按错误尺寸画。

## 如何应用
要读写桌面分栏尺寸，使用 `ui::desktop_columns` 或 `ui::nav_columns`。手柄在拖动结束时报告 `LayoutChange`。
常驻标签(工作台 `kept_page`)里存尺寸的 `on_layout` 套 `ui::layout::while_laid_out`；按键只在 `surface_shown()` 时绑定，切走时放下拖拽和弹出卡片(原先靠卸载完成)。

## 证据
`nsh-base-0.11.0/src/split_view.rs:80,84,388,393,405-413`;`nsh-core-0.11.0/src/core/frames.rs` 的 `set_frame`、`layout_tree.rs` 的 `compute_hidden_layout`;`nsh-core` `Window::restore_bounds`;`tests/mail.rs` 拖宽后重启的测试。
