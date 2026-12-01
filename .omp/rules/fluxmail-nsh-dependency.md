---
description: 引擎和协议 crate 保持独立于 NSH
scope: ["tool:edit", "tool:write"]
globs: ["**/crates/fluxmail-engine/Cargo.toml", "**/crates/fluxmail-proto/Cargo.toml"]
condition: '(?m)^\s*(?:nsh[-_][\w-]+(?:\.workspace)?\s*=|\[(?:[^\]\n]+\.)?dependencies\.nsh[-_][\w-]+\])'
interruptMode: tool-only
---
将 NSH 适配放在 app 层。引擎需要平台服务时通过 trait 注入，协议层仅定义可序列化的传输类型。
