---
description: 页面通过 store 访问邮件数据
scope: ["tool:edit", "tool:write"]
globs: ["**/src/pages/**/*.rs"]
condition: '(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+(?:crate::backend|fluxmail_(?:engine|imap|store_sqlite|autoconfig))\b'
interruptMode: tool-only
---
页面通过 `src/store/` 查询和修改邮件状态。将引擎调用和传输适配放在 `src/backend/`，再由 store 提供页面所需的方法。
