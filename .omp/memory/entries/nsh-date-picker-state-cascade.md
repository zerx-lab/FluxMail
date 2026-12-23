---
id: nsh-date-picker-state-cascade
kind: gotcha
summary: NSH date_picker 的 item_class 里 focus:bg-accent 会盖掉 selected:bg-primary，选中日期变白字浅底看不清；禁用/外月 opacity 0.3/0.5 也太淡
anchors:
  - src/ui/date_time.rs
  - theme.json
verified: 2026-12-23
---
- 症状: 弹层刚打开时焦点落在选中日，item_class 的 `focus:bg-accent` 覆盖 `selected:bg-primary`，`selected:text-primary-foreground` 白字落在 #EEF1F6 上不可读。
- 规则: 选中态只靠 `selected:bg-primary`，焦点用 `focus-visible:ring-2 ring-ring` 不设背景；hover 选中用 `selected:hover:bg-primary`。
- 禁用/外月日期用 `disabled:opacity-60 data-outside:opacity-65` 保持可读。
- 浅色 `primary` 调到 #2563EB（白字对比 5.17），`muted-foreground` 调到 #5B5F69（6.4）。
