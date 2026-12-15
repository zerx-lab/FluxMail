---
id: desktop-account-settings
kind: preference
summary: 桌面账户放左侧活动栏，默认所有账户；账户与签名设置参照网易邮箱大师，OAuth 失效从异常位置直接重新授权
anchors: [src/pages/workbench.rs, src/pages/mail.rs, src/pages/accounts.rs, src/pages/accounts/identities.rs, src/ui/notifications.rs]
verified: 2026-12-15
---
桌面收信以所有账户为默认范围，切换账户放在左侧活动栏，不在文件夹栏重复列账户。后续跨邮箱功能沿用统一范围。
用户希望桌面端沿用网易邮箱大师的邮箱选择、详情标签和签名预览交互。
同步失败时直接提供针对当前邮箱的修复动作，避免要求用户删除账户重加。
参考网易《邮箱大师桌面端使用手册》邮箱管理一节的配图。
