---
id: reader-html-first
kind: preference
summary: HTML 邮件首屏直接显示安全 HTML，不以纯文本过渡，也不等图片全部加载才显示正文
anchors: [src/pages/mail_reader.rs, src/ui/reader.rs, DESIGN.md]
verified: 2026-12-14
---
用户指出先显示纯文本再切到 HTML 会出现两次排版。保留纯文本邮件和 WebView 不可用时的回退，优化加载时不要重新引入临时文本层。
用户要求无法立即显示时保留加载动画，包括已缓存正文仍在等 WebView 首屏的情况。
