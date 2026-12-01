---
description: 界面颜色只用主题 token
scope: ["tool:edit", "tool:write"]
globs: ["**/src/**/*.rs"]
condition: '\b(?:rgba?\(\s*0x[0-9a-fA-F]{6}|Color::rgba?\()|"#[0-9a-fA-F]{3,8}"'
interruptMode: tool-only
---
颜色从 `theme()` 的 token 取(基底 `theme.json`,强调色 `themes/`)。需要新颜色时先在主题里加 token,再在 `src/ui/` 引用,不要在 Rust 里写裸 hex/rgb。
