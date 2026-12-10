---
id: nsh-rn-layout-defaults
kind: gotcha
summary: NSH 布局默认值是 React Native 的(flex_shrink 0、最小尺寸 0、列方向):flex 子项空间不足时不会自动收缩,须显式 .flex_shrink(1.0) 或 .flex_1();只写 min_w(0)+overflow_hidden 只会被裁切
anchors: [src/ui/workbench.rs]
verified: 2026-12-10
---

## 结论
- NSH 用 Taffy 排版,但 `Style::default()` 取 React Native 默认值:`flex_direction: Column`、`flex_shrink: 0.0`、`min_size: 0`。CSS 里"flex 子项默认可收缩"的直觉在这里不成立。
- 没有 `.flex_shrink(1.0)`(或带 shrink 的 `.flex_1()` / `flex_auto`)的子项保持内容宽度,溢出后由带 `overflow_hidden` 的祖先裁切;`min_w(px(0.0))` 本身不产生收缩。

## 如何应用
- 需要"空间不足时让出宽度"的行(标签条、工具栏、标题行)在该子项上显式写 `.flex_shrink(1.0)`,并让其内部文本 `flex_1().min_w(0).truncate()`。
- 收缩优先级用 shrink 因子表达:`flex_shrink` 接受响应式闭包。标题栏标签条里固定文案标签取 0.001、带动态标题的取 1.0,前者在后者收到最小宽度前不动一个像素(布局取整到 0.5pt),之后才接手剩余溢出。
- 排查溢出用 `nsh test --target macos` 里的 `app.layout(selector)`:看 `width` 与 `clipped`。

## 证据
- `nsh-core-0.9.0/src/style.rs` `impl Default for Style`:注释 "React Native defaults, which differ from CSS (and taffy) defaults",`flex_shrink: 0.0`。
- 2026-12-10:900pt 窗口下标签条 tablist 宽 558pt、`clipped: true`,末尾标签被搜索按钮截断;给 `tabs()` 加 `.flex_shrink(1.0)` 后为 523pt,带标题的标签 208→170.5pt,固定文案标签宽度不变。
