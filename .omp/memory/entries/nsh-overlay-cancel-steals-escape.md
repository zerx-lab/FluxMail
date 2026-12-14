---
id: nsh-overlay-cancel-steals-escape
kind: gotcha
summary: NSH overlay 一旦监听 on_cancel,核心就注册最高优先级的 Escape 绑定(When::Always),抢在命令面板、对话框、搜索框之前吃掉第一次 Escape;不持焦点的浮层(错误通知)不要监听 on_cancel
anchors: [src/ui/notifications.rs]
verified: 2026-12-14
---

## 结论
- `overlay().on_cancel(..)` 不是"轮到我时才收到 Escape":只要该浮层显示着,核心的 `ESCAPE_BINDING`(id `u32::MAX`,`When::Always`)就把 Escape 交给最上层监听 `onCancel` 的浮层,焦点在别处的输入框里也一样。
- 错误通知(右下角 toast)曾这样监听:通知显示期间,`⌘K` 打开命令面板后第一次 Escape 只关掉通知(同步持续失败时通知又会出现),面板要按第二次才关;对话框内的通知层同理。

## 如何应用
- 只有持有焦点或确实是当前任务的浮层(菜单、弹出框)才监听 `on_cancel`。通知靠关闭按钮(可 Tab 到达)和滑动关闭,不占 Escape。
- 这类问题 Headless 测试覆盖不到(测试里没有通知同时显示);改浮层的按键行为后用 `nsh test --target macos` 实机跑一遍 Escape 流程。

## 证据
- `nsh-core-0.9.0/src/core/overlay.rs`:`ESCAPE_BINDING`、`overlay_key_binding`("Escape's binding, while an overlay listens to `onCancel`")。
- 2026-12-10 实机探针:带通知时 `mod+k` → Escape,命令面板的 `on_cancel` 未触发;去掉通知层的 `.on_cancel(dismiss)` 后一次 Escape 即关闭,有查询时仍是先清空再关闭。
