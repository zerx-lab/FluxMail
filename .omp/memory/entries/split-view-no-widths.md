---
id: split-view-no-widths
kind: gotcha
summary: nsh_base 0.7.2 的 split_view 不暴露列宽 prop/事件,宽度无法记住;桌面三栏改用受控 dock_area(ui::columns),窗口位置用 window().restore_bounds(true)
anchors: [src/ui/columns.rs, src/store/columns.rs, src/lib.rs, src/pages/settings.rs]
verified: 2026-12-01
ttl_days: 90
---

## 结论
- `split_view` 非 iOS 内部是 dock area,但固定 320/320 起始宽度、事件丢弃(`AreaCx::new(area, |_| {}, true)`),app 拿不到也设不了列宽。
- 桌面改用公开的 `dock_area()`:受控 `layout`(一次 `normalized()` 定 id,只改 sizes,栏状态不丢)+ `on_layout_change` 存宽度;`compact(false)`(主窗口最小宽 860 > 600)。
- 窗口大小/位置/模式:`window().restore_bounds(true)`,NSH 存在 storage 键 `nsh.window:<id>`。

## 如何应用
要读写分栏尺寸就走 `ui::columns` 的 dock_area 路径;别给 NSH 打补丁。手柄在 drag 结束才发 `LayoutChange`,无需防抖。

## 证据
`nsh-base-0.7.2/src/split_view.rs` `dock_columns`;`nsh-core-0.7.2/src/element/desktop.rs` `Window::restore_bounds`;`tests/mail.rs` 拖宽后重启的测试。
