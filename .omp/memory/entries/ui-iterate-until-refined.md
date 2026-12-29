---
id: ui-iterate-until-refined
kind: preference
summary: 用户要求界面与交互持续打磨到精致：可见改动交付前要看各状态、桌面与手机、浅深色和最小窗口的画面并自行迭代，不止于功能正确
anchors: []
verified: 2026-12-29
---
用户 2026-12-29 在移动 FluxMail 账号设置后要求：“交互和UI需要持续迭代，保证精致美观，交互体验最好”。
只搬位置、行为测试通过不算完成。交付前逐项看：层级、对齐、间距是否一致，常用与危险操作是否分开，少用的表单是否收进对话框，键盘 Return 与焦点去向，手机和 900×560 窗口是否挤压。
不启动 GUI 时用 `visual-harness-macos` 里的布局导出方法看图；导出代码不写裸颜色，底色取 `theme()`，在仓库外的脚本里画 SVG，裁剪链遇到 `Modal` 要从窗口重新开始，窗口大小在 `EngineConfig.viewport` 里设(桌面打开后 `set_viewport` 不改变窗口内容)。
