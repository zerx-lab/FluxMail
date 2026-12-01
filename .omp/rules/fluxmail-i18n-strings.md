---
description: 界面文字走 tr() 与 locales
scope: ["tool:edit", "tool:write"]
globs: ["**/src/pages/**/*.rs", "**/src/ui/**/*.rs"]
condition: '\b(?:text|button|section|label|title|placeholder|accessibility_label|accessibility_hint)\(\s*(?:Variant::\w+\s*,\s*)?"(?![a-z0-9_]+(?:\.[a-z0-9_]+)+")[^"\n]*[A-Za-z\u4e00-\u9fff]'
interruptMode: never
---
用户可见文字用 `tr("key")`(`src/i18n.rs`),并把键同时加进 `locales/en.json` 与 `locales/zh.json`。若字面量不是给人看的文字(图标名、选择器、键名),忽略此提醒。
