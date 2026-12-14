---
id: verification-logging
kind: preference
summary: 邮件验证码识别要记录清楚判定过程，允许日志包含命中的验证码
anchors: [crates/fluxmail-engine/src/verification.rs]
verified: 2026-12-14
---
用户要求能从日志排查验证码识别结果，不能因敏感性省略判定记录。此偏好只涉及邮件验证码，不涉及密码、令牌或整封邮件。
