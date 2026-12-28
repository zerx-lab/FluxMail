---
name: release
description: 发布 FluxMail 桌面客户端新版本（macOS/Windows/Linux 多架构）。用于用户要求发版、打 tag、发布 release、生成或优化 Release Notes 时：更新版本、触发 GitHub Actions 打包、处理构建失败、AI 优化 Release 内容并发布。
metadata:
  version: 0.1.0
---

# release — FluxMail 桌面端快速发版

## 执行约定

- **全程用简体中文回复**。
- 用户要求发版即授权：更新版本号、提交推送 `main`、触发 release workflow、编辑并发布 GitHub Release，不再二次确认。仅当目标版本无法从用户输入或 `nsh.json` 推断时才询问。
- **每一版 Release 内容都必须先做一轮 AI 优化再发布**。禁止直接使用 GitHub 自动生成的 notes 作为最终发布内容。
- **只写可核实的事实**：功能与修复必须来自本版 git 历史、PR、README 或代码；不编造、不夸大、不写未落地的功能。
- 构建失败按根因修复并重跑；不绕过检查、不删减平台矩阵。

## 快速发版流程

1. **确定版本**
   - 读取 `nsh.json` 的 `version` / `build`；目标版本由用户指定（semver，如 `0.0.2`），未指定时按 semver 递增。
   - 同步更新 `nsh.json` 的 `version` 和 `build`（递增），以及 `src/main.rs` 的 `app_info_json` 版本号，保持一致。
2. **提交并推送**
   - `git status --short` 确认改动范围；版本号提交按 commit skill（Conventional Commits，中文）。
   - `git push origin main`，确保 workflow 在默认分支上。
3. **触发发布**
   ```sh
   gh workflow run release.yml -f version=<version> -f build=<build> -f release=true
   ```
   - 取 run id：`gh run list --workflow release.yml --limit 1 --json databaseId,status,headSha`。
   - 监控：`gh run watch <id> --exit-status --interval 30`（放后台，长构建约 1 小时）。
   - 矩阵：macOS arm64 / x86_64（均在苹果芯片 runner，x86_64 交叉编译）、Windows x64 / arm64、Linux x64 / arm64（Ubuntu 24.04，构建前加 swap）。
   - 失败排查：
     - 已完成 job：`gh run view <id> --job <job_id> --log`
     - 单独取日志：`gh api --allow-escape-sequences repos/zerx-lab/FluxMail/actions/jobs/<job_id>/logs`
     - runner 失联且日志缺失通常是 OOM；Linux fat LTO 依赖构建前的 swap 步骤。
     - 已确定修好且当前 run 注定失败时，取消无望 run 让新 run 继续（`gh run cancel <id>`）。
4. **校验草稿资产**
   ```sh
   gh release view v<version> --json isDraft,tagName,assets
   ```
   应包含 18 个资产：macOS 2 个 dmg、Windows 2 个 setup + 2 个 zip、Linux 2×3 个 deb/rpm/tar.gz，以及 6 个自更新归档 `FluxMail-<version>-{macos,linux}-{aarch64,x86_64}.tar.gz`、`FluxMail-<version>-windows-{x86_64,aarch64}.zip`。
5. **生成并 AI 优化 Release Notes**（见下节与 `template.md`），写入临时文件。
6. **发布 Release**
   ```sh
   gh release edit v<version> --notes-file <file> --title "FluxMail <version>" --draft=false --latest
   ```
7. **验证**
   ```sh
   gh release view v<version> --json isDraft,tagName,url,publishedAt,assets
   ```
   确认 `isDraft == false`、tag 为 `v<version>`、资产数量正确；回报发布链接与产物表。
8. **确认 CNB 同步与更新清单**（发布后自动触发 `cnb-mirror.yml`）
   - 清单由 workflow 用 `secrets.UPDATE_SIGNING_KEY` 签名并补传 `latest.json`、`latest.json.sig`，随后把全部资产镜像到 `cnb.cool/zerx-lab/FluxMail`（只同步 Release，不同步代码）。
   - 手动补发：`gh workflow run cnb-mirror.yml -f tag=v<version>`。
   - 验证：
     ```sh
     gh run list --workflow cnb-mirror.yml --limit 1
     curl -sI "https://cnb.cool/zerx-lab/FluxMail/-/releases/latest/download/latest.json"
     ```
     确认 latest 清单 200、CNB Release 含与 GitHub 相同的资产数量（20 个）。

## AI 优化 Release Notes（每版必做）

**输入材料**

- 变更范围：`git log <上一版本 tag>..HEAD --oneline`；首版用完整历史。
- PR 与自动 notes：`gh pr list --state merged --limit 50`、`gh release view v<version> --json body`。
- 功能定义：`README.zh-CN.md`、`DESIGN.md` 与相关代码（只写已落地的）。
- 资产信息：`gh api repos/zerx-lab/FluxMail/releases --jq '.[] | select(.tag_name=="v<version>") | .assets[] | {name, size, digest}'`。

**改写规则**

- 从用户价值重写：合并同类提交，删除琐碎提交、纯内部重构与开发过程噪音；保留用户可见的新功能、改进、修复、安全、性能、兼容性与破坏性变更/迁移说明。
- 按类别组织：新增 / 改进 / 修复 / 安全 / 发布与兼容性；没有的类别省略。
- 首版额外包含完整「功能概览」「下载与安装」「SHA-256 校验」「已知限制」。
- 下载表逐平台逐架构写明文件名、安装方式与系统要求；明确签名状态：macOS Developer ID 签名 + 公证 + staple，Windows/Linux 未签名时提示 SmartScreen 与校验 SHA-256。
- 校验值直接取 GitHub asset 的 `digest`（sha256），不手算、不编造。
- 不泄露密钥、内部主机信息；不写没有验证过的平台或功能。
- 结构使用 `.omp/skills/release/template.md`，发布前通读一遍做语言与事实校对。

## 约定

- Workflow：`.github/workflows/release.yml`（构建与 GitHub 草稿）、`.github/workflows/cnb-mirror.yml`（生成签名更新清单并镜像 CNB）；nsh CLI 版本取 `Cargo.lock` 中 `nsh-core`（当前 `v0.11.0`）。
- 资产命名：`FluxMail-<version>-{macos-arm64,macos-x86_64}.dmg`、`FluxMail-<version>-windows-{x64,arm64}-setup.exe|.zip`、`FluxMail-<version>-linux-{x64,arm64}.{deb,rpm,tar.gz}`；更新归档另用 `FluxMail-<version>-{macos,linux}-{aarch64,x86_64}.tar.gz`、`FluxMail-<version>-windows-{x86_64,aarch64}.zip`。
- 自更新：`nsh.json` 的 `updater.url` 指向 `https://cnb.cool/zerx-lab/FluxMail/-/releases/latest/download/latest.json`，`publicKey` 对应 GitHub secret `UPDATE_SIGNING_KEY`（本机私钥存 `~/.config/fluxmail/update.secret`，勿入库）。CNB 镜像用 `secrets.CNB_TOKEN`。
- 草稿由 workflow 的 `publish` job 自动创建；最终编辑与发布在本 skill 第 5–6 步完成。
