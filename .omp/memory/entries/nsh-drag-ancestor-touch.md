---
id: nsh-drag-ancestor-touch
kind: gotcha
summary: NSH 0.10 拖拽源开始拖拽时只取消按下与 responder，祖先的 on_touch 仍收到整段 Move/End；on_touch 由手指向外(最内层先)触发，邮件行头像拖拽靠 PointerSelection::grab 标记让列表不起框选
anchors: [src/pages/mail_list/pointer.rs, src/ui/mail_row.rs, tests/mail_engine.rs]
verified: 2026-12-19
---

## 结论
- `drag_value` 源一旦越过拖拽阈值，核心 `start_drag` 只做 `cancel_press`、`yield_responder`、阻断原生滚动；祖先 `on_touch` 监听不会收到 Cancel，照常收到 Move/End。
- 组件 `on_touch` 按 `TouchPoint::path` 从手指向外依次触发：内层视图的 Start 先于外层。

## 如何应用
- 列表外层用 `on_touch` 做框选(`PointerSelection`)，行内拖拽把手须在自己的 `on_touch` Start 里置标记，外层 Start 读出并清零(`grabbed.replace(false)`)，不建框选手势。
- 标记在外层 Start 消费，不依赖 End/Cancel 复位；拖拽结束时外层可能收不到 End。

## 证据
- `nsh-core-0.10.1/src/core/drag.rs` `start_drag`；`core/touch.rs` 模块注释 "hear them from the finger outwards"。
- 修复前 headless 拖头像到阅读区后屏幕出现 "1 selected"；`dropping_a_row_*` 测试断言无选中。
