---
id: nsh-part-state-styles
kind: gotcha
summary: NSH 0.9.0 组件部件样式(item_style 等 TextPartStyle/StyleRefinement)没有 focus:/hover: 变体方法,状态样式只能走 *_class 主题类(如 focus:bg-accent);View::expanded_style 收 Style 值不收闭包
anchors: [src/ui/palette.rs, src/ui/menu.rs]
verified: 2026-12-10
---

## 结论
- `command().item_style(|s: StyleRefinement| ..)` 里调 `.focus(..)` 编译失败:`StyleRefinement` 无状态变体方法;状态变体只在元素构建器上(`builder.rs` 的 `hover/focus/active`)。
- 部件的高亮、按下等状态用 `item_class(Some("focus:bg-accent active:bg-accent".into()))`,类名用主题令牌(`bg-accent`),不算裸颜色。先例:`slider` 的 `thumb_class`。
- `View::expanded_style(impl IntoReactive<Style>)`:传 `Style::from(StyleRefinement::default().bg(..))`;闭包会报 `IntoReactive<Style>` 不满足。

## 如何应用
给 nsh_base 组件的部件(列表行、拇指、轨道)加状态样式时直接用 `*_class`;元素本身用构建器的 `.hover()` 等。

## 证据
`nsh-base-0.9.0/src/command.rs` `item_class` 文档("`focus:` while highlighted");`nsh-core-0.9.0` 的 `hover/focus/active` 只在 `element/builder.rs`,`style.rs` 无;2026-12-06 `cargo check` 报 `no method named focus found for StyleRefinement`。
