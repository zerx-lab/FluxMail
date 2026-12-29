---
id: cloud-private-repo
kind: decision
summary: 云端指 FluxMail 的运营管理后台,不是网页邮箱;不开源,放同级私有仓库 FluxMailCloud:后端 Go,前端 React + Tailwind + TanStack 且不做 SSR;首期只有统计与用户账号、单管理员;账号独立,不与 FluxCloud 打通
anchors: [src/cloud.rs, src/store/cloud.rs, src/pages/settings/cloud.rs]
verified: 2026-12-29
---

- 用户说的“云端”是运营方用的管理后台。曾误做成网页邮箱加托管引擎(`fluxmail-engined`),用户更正后选择全部删除,不要再往那个方向做。
- 首期范围由用户选定:概览统计、用户账号；随后加入邮箱配置同步(见 [settings-sync](settings-sync.md))。版本发布、公告、反馈、商业未选,做之前先问。后台只有一个管理员,没有角色。
- 不放本仓库再忽略:公开仓库里被忽略的目录没有历史、备份和 CI,`git add -f` 会公开它,`git clean -fdx` 会删掉它;`members = ["crates/*"]` 还会把私有依赖写进公开的 `Cargo.lock`。
- 用户指定后端用 Go 而非 Rust,前端用 React + Tailwind + TanStack,不做 SSR。
- 应用:服务端不链接本仓库的 AGPL 代码,两边只经 HTTP 往来;客户端部分写在本仓库并开源。

证据:用户在 2026-12-29 会话中的选择与更正。
