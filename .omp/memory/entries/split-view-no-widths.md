---
id: split-view-no-widths
kind: gotcha
summary: NSH split_view 可用 sidebar_width/content_width 设 min/ideal/max,但不报告用户拖动后的宽度;桌面仍用受控 dock_area 保存和恢复列宽,用 window().restore_bounds(true) 恢复窗口位置
anchors: [src/ui/columns.rs, src/store/columns.rs, src/lib.rs]
verified: 2026-12-25
ttl_days: 90
---

## 结论
- `split_view` 在 iOS / Mac Catalyst 上由系统分栏;其他平台内部是 dock area,起始宽度默认 200/320。`sidebar_width`、`content_width` 可设 `min`/`ideal`/`max`,但对外事件只有 `ColumnVisibilityChange`,拿不到用户拖动后的宽度,因此无法靠它持久化列宽。
- 桌面用独立持久裁剪壳(`ElementRef::animate_layout` + `resize_handle`)承载侧边栏以实现收起/展开双向宽度缓动，列表与阅读栏用受控 `dock_area` 恢复列宽；收起侧栏时保留上次展开的宽度。窗口最小宽度为 900pt。
- 窗口大小/位置/模式:`window().restore_bounds(true)`,NSH 存在 storage 键 `nsh.window:<id>`。

## 如何应用
要读写桌面分栏尺寸，使用 `ui::desktop_columns`。手柄在拖动结束时报告 `LayoutChange`。

## 证据
`nsh-base-0.11.0/src/split_view.rs:80,84,388,393,405-413`;`nsh-core` `Window::restore_bounds`;`tests/mail.rs` 拖宽后重启的测试。
