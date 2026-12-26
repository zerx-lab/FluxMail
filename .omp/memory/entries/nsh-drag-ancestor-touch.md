---
id: nsh-drag-ancestor-touch
kind: gotcha
summary: NSH 0.11.0 拖拽源开始拖拽时只取消按下与 responder,祖先的 on_touch 仍收到整段 Move/End;on_touch 由手指向外(最内层先)触发,邮件行头像拖拽靠 PointerSelection::grab 标记让列表不起框选;放下的命中不看滚动裁剪;目标包在滚动区外时自动滚动不再发 DragOver,落点要在 on_scroll 里重算
anchors: [src/ui/band.rs, src/ui/mail_row.rs, tests/mail_engine.rs, src/ui/calendar/drag.rs, src/ui/calendar/hours.rs]
verified: 2026-12-25
---

## 结论
- `drag_value` 源一旦越过拖拽阈值，核心 `start_drag` 只做 `cancel_press`、`yield_responder`、阻断原生滚动；祖先 `on_touch` 监听不会收到 Cancel，照常收到 Move/End。
- 组件 `on_touch` 按 `TouchPoint::path` 从手指向外依次触发：内层视图的 Start 先于外层。
- 放下的目标按整帧命中(`drop_hit`),不看滚动容器的裁剪:滚出视野的部分仍会接住标题栏、表头上的放下。
- `DragOver` 只在指针相对目标的位置变化时才发。指针停在滚动区边缘 16pt 内会自动滚动:目标在滚动内容里时位置随之变化,会继续收到;目标包在滚动区外面时位置不变,收不到。

## 如何应用
- 列表外层用 `on_touch` 做框选(`PointerSelection`)，行内拖拽把手须在自己的 `on_touch` Start 里置标记，外层 Start 读出并清零(`grabbed.replace(false)`)，不建框选手势。
- 标记在外层 Start 消费，不依赖 End/Cancel 复位；拖拽结束时外层可能收不到 End。
- 可滚动内容的拖放目标放在滚动区外层，用滚动偏移换算位置，并在 `on_scroll` 里用上次的位置重算(`ui/calendar/drag.rs` 的 `drop_area_by`)。
- 按压才记住「拖的是什么」时，须在根部 `on_touch` 的 Start 清掉上一次的(`Drags::begin`),否则拖到不可拖的内层会移动上次按过的那个。

## 证据
- `nsh-core-0.11.0/src/core/drag.rs` `start_drag`；`core/touch.rs` 模块注释 "hear them from the finger outwards"。
- 修复前 headless 拖头像到阅读区后屏幕出现 "1 selected"；`dropping_a_row_*` 测试断言无选中。
