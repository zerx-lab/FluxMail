---
id: mail-parser-charset-gaps
kind: gotcha
summary: mail-parser(full_encoding)把 ISO-2022-KR 与 HZ-GB-2312 整段替换为占位符,引擎在 parse/charsets.rs 自行解码;新增字符集问题先查这里
anchors: [crates/fluxmail-engine/src/parse/charsets.rs, Cargo.toml]
verified: 2026-12-10
---

## 结论
`mail-parser` 1.x 即使开 `full_encoding`,对 ISO-2022-KR 和 HZ-GB-2312 也不解码(`decoders/charsets/mod.rs` 按 WHATWG 当作 replacement)。FluxMail 在解析层识别这两个 charset 标签并自写解码(EUC-KR 表经 SO/SI 切换;GB2312 表经 `~{ ~}` 切换),正文与头部编码字都走这条路。

## 如何应用
- 报告某字符集乱码时，先确认 mail-parser 是否把它列为 replacement,而不是怀疑 MIME 解析。
- 升级 mail-parser 后，若上游开始支持，删掉自写路径而不是叠加。

## 证据
2026-12-03 MessageContent 切片实现并加单测(parse/charsets.rs)。
