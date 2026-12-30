---
id: nsh-overlay-cancel-steals-escape
kind: gotcha
summary: NSH overlay 监听 on_cancel 会抢先消费 Escape；受控 dialog 须设 close_on_escape(false) 才能返回子页或等待放弃确认；非输入控件的方向键用聚焦时绑定的 on_key_with，capture_keys/on_key_down 在 Headless 收不到
anchors: [src/ui/notifications.rs, src/ui/dialog.rs, src/ui/pane_grid.rs, src/ui/dynamic_island.rs, tests/folders.rs, tests/contacts.rs, tests/mail_engine.rs]
verified: 2026-12-22
---

## 结论
- `overlay().on_cancel(..)` 不是"轮到我时才收到 Escape":只要该浮层显示着,核心的 `ESCAPE_BINDING`(id `u32::MAX`,`When::Always`)就把 Escape 交给最上层监听 `onCancel` 的浮层,焦点在别处的输入框里也一样。
- 错误通知(右下角 toast)曾这样监听:通知显示期间,`⌘K` 打开命令面板后第一次 Escape 只关掉通知(同步持续失败时通知又会出现),面板要按第二次才关;对话框内的通知层同理。

## 如何应用
- 只有持有焦点或确实是当前任务的浮层(菜单、弹出框)才监听 `on_cancel`。通知靠关闭按钮(可 Tab 到达)和滑动关闭,不占 Escape。
- `dialog` 不同于 `overlay`。默认 Escape / Android 返回发出 `on_cancel` 后仍原生关闭，不理会回调内切页或异步确认。用 `.close_on_escape(false)` 保留事件，让应用决定何时卸载。
- 动态子页内新控件的 `ElementRef` 在首次 `effect` 时可能还没挂载。颜色单选、配额页返回按钮与通知岛回复框在首次布局后聚焦一次，避免重新布局抢焦点。
- 可聚焦的普通 `view` 要响应方向键时，用 `on_focus_in`/`on_focus_out` 维护信号，聚焦期间在 `effect` 里 `on_key_with` 绑定(连续按住需 `repeat: true`)，见 `pane_grid.rs` 的接缝。

## 证据
- NSH 0.9.0 `element/host.rs` 的 `close_on_escape`、`nsh-testing` 的 `Headless::go_back`；文件夹颜色页按 Escape 原先整个对话框消失，改为返回列表后可按 Enter 重开菜单。
- `nsh-core-0.11.0/src/core/overlay.rs`:`ESCAPE_BINDING`、`escape_binding`("The binding id of Escape while an overlay listens to `onCancel`")。
- 2026-12-10 实机探针:带通知时 `mod+k` → Escape,命令面板的 `on_cancel` 未触发;去掉通知层的 `.on_cancel(dismiss)` 后一次 Escape 即关闭,有查询时仍是先清空再关闭。
