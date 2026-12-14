---
id: nsh-bound-overrides-static-style
kind: gotcha
summary: NSH StyleRefinement::resolved 先应用静态属性再执行响应式闭包，圆形按钮只设 .rounded_full()，不能先绑定 .rounded(fn)
anchors: [src/ui/button.rs, src/ui/reader.rs]
verified: 2026-12-14
---

## 结论
在 NSH 0.9.0 中，静态样式（如 `.rounded_full()` → `px(9999.0)`）写入 `StyleRefinement.entries`，而响应式样式（如 `.rounded(small_radius)`）写入 `StyleRefinement.bound`。`resolved()` 先拷贝 `entries` 再执行 `bound`，导致响应式圆角总是覆盖静态 `.rounded_full()`。

## 如何应用
- 复用公共按钮构造器（如 `styled_with`、`menu_trigger`）时，若需要圆形/胶囊按钮，不要先 `.rounded(fn)` 再在外部追加 `.rounded_full()`；应在构造时分支决定静态 `.rounded_full()` 还是响应式 `.rounded(...)`。

## 证据
- `nsh-core-0.9.0/src/element/style.rs` `bind_value` 与 `resolved()`。
- `src/ui/reader.rs::toolbar_button` 直接设静态圆角，`src/ui/button.rs` 将圆形与响应式圆角分支分开，避免悬停时退回 4pt 圆角矩形。
