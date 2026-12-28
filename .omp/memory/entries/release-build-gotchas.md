---
id: release-build-gotchas
kind: gotcha
summary: 桌面发版:Linux arm64 跑 fat LTO 会把 8GB runner 一起 OOM 掉(日志都传不上),构建前须建 /swapfile-ci 4G swap(用 dd 兜底);macOS x86_64 在苹果芯片 runner 用 rustup target add x86_64-apple-darwin 交叉构建,Intel runner 编译超 1h40m 且 DMG 步骤失败;每版 Release 内容须按 .omp/skills/release/ 做 AI 优化后发布;workflow 另产 6 个更新归档供 CNB 镜像与自更新
anchors: [.github/workflows/release.yml, .omp/skills/release/SKILL.md]
verified: 2026-12-28
ttl_days: 120
---

- 发布统一用 `.github/workflows/release.yml`,矩阵覆盖 macOS(arm64/x86_64)、Windows(x64/arm64)、Linux(x64/arm64),产出 12 个安装资产 + 6 个更新归档;发布后由 `cnb-mirror.yml` 生成签名更新清单并同步 CNB。
- Linux arm64:8GB 运行器跑 `profile.runner`(fat LTO + codegen-units=1)会 OOM;OOM killer 连 actions runner 一起杀掉,表现为 job 失联且无日志;需在构建前加 4G swap,`fallocate` 在 arm64 runner 上对 /swapfile 报 Text file busy,用独立路径 `/swapfile-ci` 并在失败时回退 `dd`。
- macOS x86_64:Intel runner 编译约 1h40m 且 hdiutil 建 DMG 失败;改在 macos-15(苹果芯片)加 `x86_64-apple-darwin` target 交叉构建可成功(约 40-50 分钟)。
- 缓存命中时各平台构建约 20-30 分钟,冷构建约 40-80 分钟;并发组 `release-<version>` 默认排队,不必要时可取消旧 run。
- 每版 release notes 必须先做 AI 优化(用户价值分类、下载表、签名状态、SHA-256 digest、已知限制),流程与模板见 `.omp/skills/release/`。
