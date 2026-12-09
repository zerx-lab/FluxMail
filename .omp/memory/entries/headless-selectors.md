---
id: headless-selectors
kind: gotcha
summary: Headless 选择器:滑杆角色是 adjustable;nav_page 页头动作在应用页头与系统页头各一份需 nth=0;Screen::shows 只认文字、选择器用 matches;窗口属性要按窗口节点合并 OpenWindow 与 SetAttributes 命令
anchors: [tests/appearance.rs, tests/mail.rs, src/ui/switch.rs]
verified: 2026-12-09
ttl_days: 90
---

## 结论
- `nsh_base::slider` 的角色是 `AccessibilityRole::Adjustable`,选择器写 `role:adjustable[名称]`,`role:slider` 匹配不到。
- `nav_page` 的页头动作在 Headless 里同时出现在应用页头与系统页头,`role:button[X]` 匹配 2 个,写 `>> nth=0`。
- 同名单选(主题与语言都有 "System")用组限定:`role:radiogroup[Language] >> role:radio[System]`。
- `switch` 的无障碍名称默认拼接所有子文字(标签 + 说明),要按标签选中须显式 `accessibility_label`。
- 窗口初始属性在 `DesktopCommand::OpenWindow(open).options.attributes`,之后的变化才是 `SetAttributes`;读窗口状态要按顺序合并两者,且只合并 `commands()` 里节点与该窗口 `OpenWindow` 相同的 `SetAttributes`(设置窗口也会发)。
- 切换语言:`set_environment` 里设 `env.locale` 与 `env.locale_settings.languages`(`Languages::parse` 公开但 doc(hidden))。
- `Screen::shows(text)` 只按文字查找,传 `role:..`/`text:..` 选择器恒为 false;选择器用 `matches(sel)?` 或 `count(sel)?`。被导航页盖住(不在屏上)的视图不计入 `count`,也按不到。
- `nsh_base::command` 的行是 `role:option[标题]`,搜索框按占位符选 `text:<placeholder>`。

## 证据
`tests/appearance.rs` 的 `OPACITY` 和 `window_attributes`，以及 `tests/mail.rs` 的分栏手柄和返回按钮选择器。NSH 0.8.0 的 `slider.rs` 仍使用 `AccessibilityRole::Adjustable`。
