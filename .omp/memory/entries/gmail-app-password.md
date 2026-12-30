---
id: gmail-app-password
kind: decision
summary: Gmail 的非 OAuth 登录选应用专用密码走 IMAP/SMTP，不做刷新令牌导入；Google 不在 OAuth 之外签发 Gmail 令牌
anchors: [crates/fluxmail-proto/src/settings.rs, src/pages/account_form.rs, src/store/gmail.rs]
verified: 2026-12-28
---

- 结论：用户要求 Gmail 不只能 OAuth 登录，在应用专用密码与导入刷新令牌之间选了前者。
- 原因：Gmail API 只接受 OAuth 令牌；导入刷新令牌仍要用户自备 OAuth 客户端。应用专用密码只能用于 IMAP/SMTP，因此这类账户是 IMAP 账户，没有 Gmail API 专属能力。
- 应用：App 与 MCP 共用 `GmailSettings::with_app_password`。密码框与「其他邮箱」的密码分开存，避免发给别的服务器。Google 展示的密码带空格，由 `entered_secret` 去掉。
