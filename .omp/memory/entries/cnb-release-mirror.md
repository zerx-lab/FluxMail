---
id: cnb-release-mirror
kind: decision
summary: Release 镜像到 CNB(源码不同步);cnb-mirror.yml 在 release published 时检出 tag,用 UPDATE_SIGNING_KEY 从 6 个更新归档生成 latest.json/.sig 再上传 GitHub 与 CNB;CNB Release 需 target_commitish,仓库仅有占位 README 的 main;nsh 0.11 在苹果芯片交叉构建 macOS x64 时更新归档名带宿主机 arch,workflow 按矩阵改名;应用内自更新读资源里的 nsh-updater.json,用 nsh-updater 0.11 与 nsh fetch(需 capabilities.network 放行 cnb.cool)
anchors: [nsh.json, .github/workflows/cnb-mirror.yml, .github/workflows/release.yml, src/updates.rs, src/pages/settings/about.rs]
verified: 2026-12-28
ttl_days: 180
---

- CNB 仓库 `zerx-lab/FluxMail` 只同步 Release,不同步源码;仅留一个占位 `README.md` 提交在 `main` 上。CNB 创建 Release 必须带存在的 `target_commitish`(`main`),会自动打 tag;直接 POST 空仓库报 `target_commitish is required`/`invalid commit revision`。
- 发布链路:`release.yml` 每平台多传一个 `update-FluxMail-*` artifact(6 个 `FluxMail-<version>-<os>-<arch>.<ext>` 更新归档),`publish` job 把它们一并挂到 GitHub 草稿。`release: published` 触发 `cnb-mirror.yml`:检出 tag 解析 `nsh-core` 版本,下载 6 个更新归档,用 `secrets.UPDATE_SIGNING_KEY` 跑 `nsh update-manifest --base-url https://cnb.cool/zerx-lab/FluxMail/-/releases/download/<tag>` 生成 `latest.json`/`.sig` 补传 GitHub,再由 `cnb_mirror.ts` 按 sha256 差异同步全部资产(含 latest.json),并设 `make_latest`。旧版无更新归档时跳过清单只镜像资产。
- macOS x86_64 交叉构建在苹果芯片 runner 上:`nsh package` 按宿主机 arch 命名更新归档(`macos-aarch64`),workflow 按矩阵目标 arch 重命名为 `macos-x86_64`;Linux/Windows 归档名用上游 arch(`x86_64`/`aarch64`),与安装包的 `x64`/`arm64` 不同,脚本匹配时勿混。
- 自更新:Rust 应用无 JS updater,`src/updates.rs` 用 `nsh-updater` 0.11 + `nsh_core::element::fetch`;`Installation::current` 要求传入与安装目录 `resources/assets/nsh-updater.json` 完全一致的字节,因此运行时从磁盘读回该文件。`nsh.json` 与 `lib.rs` 的 `CAPABILITIES_JSON` 都需放行 `network.hosts: ["cnb.cool", "*.cnb.cool"]`;开发运行无该文件,界面提示仅安装版可自更新。
- 密钥:签名私钥只存 GitHub secret `UPDATE_SIGNING_KEY` 与本机 `~/.config/fluxmail/update.secret`;CNB 令牌存 `secrets.CNB_TOKEN` 与本机 `~/.config/cnb/fluxmail-token`(仅该仓库 `repo-code:rw,repo-release:rw`)。
- 验证证据:`bun .github/scripts/cnb_mirror.ts v0.0.1` 已把 12 个现有资产镜像到 CNB,`/releases/latest/download/FluxMail-0.0.1-macos-arm64.dmg` 返回 200;本地 `nsh update-manifest` 用配置公钥校验通过。
