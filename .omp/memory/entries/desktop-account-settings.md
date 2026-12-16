---
id: desktop-account-settings
kind: preference
summary: 桌面活动栏上下分组，导航靠上，外观与设置贴底；默认所有账户；账户与签名设置参照网易邮箱大师，OAuth 失效就地重新授权
anchors: [src/pages/workbench.rs, src/ui/workbench.rs, src/pages/mail.rs, src/pages/accounts.rs, src/pages/accounts/identities.rs, src/ui/notifications.rs]
verified: 2026-12-16
---
桌面活动栏按使用频率上下分组：写信和导航在上方，主题切换、外观与设置在下方。窗口变高时不要让两组挤在顶部。
桌面收信以所有账户为默认范围，沿用标题栏切换和侧栏账户目录。
用户希望桌面端沿用网易邮箱大师的邮箱选择、详情标签和签名预览交互。
同步失败时直接提供针对当前邮箱的修复动作，避免要求用户删除账户重加。
参考网易《邮箱大师桌面端使用手册》邮箱管理一节的配图。
