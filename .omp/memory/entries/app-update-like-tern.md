---
id: app-update-like-tern
kind: preference
summary: 应用更新的视觉与交互照 Tern:后台静默检查下载，就绪时提示一次并在标题栏常驻“重启以更新”胶囊；替换应用前必须先调 nsh_core::restart::remember_program，否则 restart() 会启动被移走的旧程序；NSH fetch 无下载进度，用 Range 分段取
anchors: [src/store/updates.rs, src/updates.rs, src/ui/updates.rs, src/pages/settings/about.rs, src/store/residency.rs]
verified: 2026-12-28
---

- 用户要求更新界面采取与 `zerx-lab/tern` 一样的视觉和交互逻辑，参照 `app/tern/src/view/update.rs` 与 `styles/update.css`。
- 不用 NSH 自带的更新弹窗(`prompt_for_update`)，它只在应用主动调用时出现。
- 没有照搬 Tern 的“回到上一版本”:SQLite 库拒绝更新版本的 schema，退回旧版可能打不开数据库。
- 暂存(`Installation::stage`)在下载后完成，退出或重启时只剩 `Staged::finish` 的几次重命名。
- `remember_program` 的依据见 nsh-core 0.11.0 `src/restart.rs` 的文档注释。
