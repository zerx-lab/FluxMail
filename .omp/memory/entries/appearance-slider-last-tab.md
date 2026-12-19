---
id: appearance-slider-last-tab
kind: gotcha
summary: 外观设置页的模糊强度滑杆必须是最后一个 Tab 停靠点(tests/appearance.rs 用 shift+tab 聚焦它);新增设置行放在“窗口”分区之前
anchors: [src/pages/appearance.rs, tests/appearance.rs]
verified: 2026-12-19
---
结论:`appearance_settings_view` 里“窗口”分区(玻璃、透明度、模糊模式、模糊强度)必须排在最后,新增开关或分区插在它前面。

原因:`custom_blur_is_independent_of_tint_and_survives_switching_modes_and_restarting` 从页尾 `shift+tab` 一次聚焦强度滑杆(指针按下不给桌面滑杆键盘焦点)。在窗口分区后面加一行 switch 会让 shift+tab 落到新控件上，测试等不到 `0%`。

证据：网站图标开关最初加在窗口分区后，该测试失败;移到语言与窗口之间后 8 个外观测试全过。
