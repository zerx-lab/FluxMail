---
id: website-tern-editorial
kind: preference
summary: 官网借鉴 stencil.so/tern 的编辑式双栏 hero、编号章节、吸顶章节目录、轻量滚动揭示和手动主题切换，但保持邮箱客户端的克制；下载信息取 CNB 镜像 latest.json 的版本并按固定安装包命名拼链接，移动端仅标注开发中
anchors: [website/src/routes/index.tsx, website/src/lib/release.ts, website/src/content/zh.ts]
verified: 2026-12-28
---

## 结论

官网设计方向：学 Tern 的结构与节奏（左文右产品窗口、01–04 章节编号与吸顶目录、等宽字标签、滚动揭示、明暗主题切换），不学其赛博/粒子氛围，保留 FluxMail 的纸白、石墨灰和局部身份色。下载页只列桌面端（macOS、Windows、Linux），Android 与 iOS 只写“开发中”。

## 原因

用户喜欢 Tern 的官网但认为对邮箱客户端过于花哨；桌面版 0.0.2 已发布，移动端尚未完成，下载要逐步切到 CNB 镜像。

## 如何应用

- 页面动效只用主题 token；新增段落沿用 `SectionHead` / `reveal` / `hero-rise`，尊重 `prefers-reduced-motion`。
- 官网版本号来自 CNB `latest.json`；`release.ts` 的 `installers` 列表必须与 `.github/workflows/release.yml` 的资产名一致，否则下载页链接会失效。
- 不要再从 GitHub API 拉 release（匿名限流），也无需 `FLUXMAIL_RELEASE_MANIFEST` 环境变量。

## 证据

- `website/src/routes/index.tsx`、`website/src/components/chapter-strip.tsx`、`website/src/components/theme-toggle.tsx`。
- `website/src/lib/release.ts` 的 `parseMirrorManifest` 与 `website/src/lib/release.test.ts`。
