---
id: headless-ios-split-view
kind: gotcha
summary: Headless 默认 Os 是 iOS,split_view 在 iOS 是系统 UISplitViewController、Headless 不布局(按钮报 covered);手机分栏测试设 Os::Android
anchors: [tests/accounts.rs, tests/mail.rs, src/pages/mail.rs]
verified: 2026-12-02
ttl_days: 90
---

## 结论
- `EngineConfig::new` 的默认环境是 iOS 手机。邮件窗口在非桌面用 `nsh_base::split_view`,它在 iOS 交给系统 `UISplitViewController`,Headless 不模拟它:三栏文字都在树里,侧边栏按钮按下报 "is covered: a press there reaches view:N"。
- 手机上要按分栏里的控件(侧边栏邮箱、Settings),测试里设 `config.environment.os = Os::Android`;Android 走 NSH 自己的紧凑分栏,一次一栏,应用显示返回。桌面(`is_desktop()`)不走 split_view,是 `ui::columns` 的 dock_area,不受此影响。

## 如何应用
新增涉及邮件窗口的手机测试时用 Android;iOS 的分栏行为只能真机 / 模拟器目测。

## 证据
`tests/accounts.rs` 的 `start`、`tests/mail.rs` 的 `phone`;改前默认 iOS 时 `settings_with` 按 `role:button[Settings]` 失败。
