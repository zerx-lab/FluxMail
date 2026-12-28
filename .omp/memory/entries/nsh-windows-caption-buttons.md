---
id: nsh-windows-caption-buttons
kind: gotcha
summary: NSH 0.11.0 Windows 上 transparent 窗口按 frameless 处理，不画系统标题按钮；要让 app 自绘需设 TitleBarOptions.controls = App 并用 window_control 视图（不能加 on_press，否则命中测试不再当窗口框架）
anchors: [src/ui/window_controls.rs, src/ui/titlebar.rs, src/ui/dialog.rs, src/ui/appearance.rs]
verified: 2026-12-28
---
结论：FluxMail 开玻璃时 Windows 主窗口 `attributes.transparent = Some(true)`，NSH 的 `Attrs::frameless()` 把透明窗口视为无边框，`hidden_title_bar()` 为 false，所以系统（以及 NSH 自绘的）关闭/最大化/最小化按钮全部消失，只剩 Alt+F4 或任务栏。

做法：Windows 上把 `TitleBarOptions.controls` 设为 `TitleBarControls::App`，在标题栏尾部放 `ui/window_controls::caption_controls()`：三个 46×38pt 的 view，分别标 `.window_control(WindowControl::{Minimize, Maximize, Close})`，由 NSH 的 `WM_NCHITTEST` 返回 HTMINBUTTON/HTMAXBUTTON/HTCLOSE 并走系统点击（含 Win11 贴靠布局与 UIA Invoke）。最大化状态读 `current_window().state().mode` 切换图标与“还原”名称。

坑：`window_control` 视图不要加 `on_press`/触摸事件——`window_part_at` 遇到带 press/touch 的更近视图会直接返回 None，按钮就不再是窗口框架的一部分。悬停用 `.hover()` 与 `.group()` + `.group_hover()`；鼠标按下由 NSH 在非客户区处理，视图收不到，`.active()` 不会生效。透明窗口的 `title_bar()` 全为 0，不能据此决定是否挂载标题栏。`dialog()` 的遮罩盖住窗口根，对话框层要再放一份按钮（`caption_layer()`）。macOS/Linux 保持 `TitleBarControls::System`。

证据：2026-12-28 在 zero-pc 的 Win10 VM 验证最小化、最大化/还原、关闭悬停（浅/深色）；`tests/appearance.rs` 的 `windows_draws_its_own_caption_buttons_for_the_hidden_title_bar` 覆盖按钮出现与 controls 属性。
