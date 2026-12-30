---
id: nsh-style-gotchas
kind: gotcha
summary: NSH 样式与控件五坑:响应式样式总是覆盖静态样式(圆形按钮只设 .rounded_full(),不先绑定 .rounded(fn));布局用 React Native 默认值(flex_shrink 0),要让出宽度须显式 .flex_shrink(1.0) 或 .flex_1();部件样式(item_style 等)没有 focus:/hover: 方法,状态走 *_class 主题类;date_picker 的 focus:bg-accent 会盖掉 selected:bg-primary,焦点改用 focus-visible:ring;nsh_base 的 button 丢掉 PressEvent,双击(clicks)要用带 Button 角色的可聚焦 view
anchors: [src/ui/button.rs, src/ui/workbench.rs, src/ui/palette.rs, src/ui/menu.rs, src/ui/date_time.rs, theme.json]
verified: 2026-12-25
---

## 结论
- **响应式覆盖静态**:`StyleRefinement::resolved()` 先拷贝静态 `entries`,再执行响应式 `bound`。先 `.rounded(fn)` 再追加 `.rounded_full()` 无效。
- **布局默认值**:`Style::default()` 是 `Column`、`flex_shrink: 0.0`、`min_size: 0`。没有 `.flex_shrink(1.0)` 的子项保持内容宽度,溢出后被 `overflow_hidden` 的祖先裁切;`min_w(px(0.0))` 本身不产生收缩。
- **部件状态样式**:`StyleRefinement` 没有 `.focus(..)`、`.hover(..)`,状态变体只在元素构建器上。`View::expanded_style` 收 `Style` 值,不收闭包。
- **日期选择器**:弹层打开时焦点落在选中日,`item_class` 的 `focus:bg-accent` 覆盖 `selected:bg-primary`,白字落在浅底上不可读。

- **按钮没有点击次数**:`ButtonElement::on_press` 收 `Listener<()>`,`clicks` 与修饰键都拿不到。macOS 的点击次数跟着指针走，不跟着行走，首击若让行移动，第二击会落到别的行，须比对首击的 id。

## 如何应用
- 要双击的行用 `ui::list` 的 `selectable_view`。
- 公共按钮构造器(`styled_with`、`menu_trigger`)在构造时分支决定静态 `.rounded_full()` 还是响应式 `.rounded(..)`。
- 要让出宽度的行(标签条、工具栏、标题行)写 `.flex_shrink(1.0)`,内部文本写 `flex_1().min_w(0).truncate()`。收缩优先级用因子表达:标题栏标签条的固定文案取 0.001,动态标题取 1.0。
- 排查溢出用 `nsh test --target macos` 的 `app.layout(selector)`,看 `width` 与 `clipped`。
- 列表行、拇指、轨道的状态用 `item_class(Some("focus:bg-accent".into()))` 这类主题类,不算裸颜色。
- 日期选择器的选中态只靠 `selected:bg-primary`(悬停用 `selected:hover:bg-primary`),焦点用 `focus-visible:ring-2 ring-ring` 不设背景;禁用/外月日期用 `disabled:opacity-60 data-outside:opacity-65`。浅色 `primary` #2563EB(白字对比 5.17),`muted-foreground` #5B5F69(6.4)。

## 证据
- `nsh-core-0.11.0/src/element/style.rs:1038-1057`、`src/style.rs:2467-2481`、`src/element/builder.rs:2830-2854`、`nsh-base-0.11.0/src/command.rs:481`。
- 2026-12-10:900pt 窗口下标签条宽 558pt 且被裁切;加 `.flex_shrink(1.0)` 后为 523pt。
