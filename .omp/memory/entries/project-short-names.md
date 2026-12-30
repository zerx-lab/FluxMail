---
id: project-short-names
kind: preference
summary: 用户用语:“FM”指本项目 FluxMail;“cloud 侧”指同级私有仓库 FluxMailCloud
anchors: []
verified: 2026-12-29
---

- “FM” = 本仓库 FluxMail(客户端与引擎)。
- “cloud 侧” = `../FluxMailCloud`(Go 服务 + React 管理后台),背景见 [cloud-private-repo](cloud-private-repo.md)。
- 应用:用户说“cloud 侧”时到 FluxMailCloud 改,并遵守该仓库的 `AGENTS.md`;本仓库的 `src/cloud.rs`、`src/store/cloud*` 是 App 侧,属于 FM。

证据:用户在 2026-12-29 会话中指定。
