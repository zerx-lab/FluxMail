---
name: lean-verify
description: 验证 FluxMail 的 Rust 契约、邮件策略模型、记忆索引与数学命题。用于 hax、Lean、形式化验证及相关核心逻辑改动。
---

# FluxMail 形式化验证

先写出输入范围、成功和失败结果、边界值和外部假设。检查前提是否可满足。发现反例时给出具体输入、期望和实际差异。证明失败本身不构成反例。

- 每次开发核对新增、修改、删除及调用方。`task formal:dev` 默认相对 `origin/main` 的分叉点，无远端时用 `HEAD`。生产 Rust 或提取目标有差异会列出位置并以非零退出。逐项核对，包括 worker、后台定时任务和宿主调用。纯视觉、文案变更说明不适用范围。
- 在 `scripts/formal/features.ts` 关联功能入口与规格。新增 Query、Command、Event 不得漏登。外部行为登记假设、crate 和测试全名，集成测试另填 `integration` 目标。`task formal` 和 `task formal:coverage` 按全名执行，忽略或漏跑均失败。核对测试能观察到相关行为，不得用无关契约或边界豁免可提取逻辑。
- 首次使用 `task formal:setup`。`task formal` 执行离线脚本测试、记忆配对、策略模型、Rust 提取、契约验收和变异检查。
- `hax.toml` 是提取清单。Cargo 包名用连字符，Rust 路径用下划线。`task formal:rust -- engine` 或 `task formal:rust -- protocol` 重新提取。检查 `Extraction/Funs.lean` 和 `Assumptions/`，不要手改生成物。
- 在 `<模块>/Spec/` 声明 `<模块>.Spec.<名称> : Prop`，直接引用提取的函数，覆盖完整输入域及返回值。在 `Verification/` 或 `Invariants/` 给出同名 `<模块>.<名称>` 定理并从模块根导入。用 `task formal:rust -- engine Engine Engine.release_spec` 核对指定定理。验收会检查所有规格、来源、类型和公理依赖。
- 保留原规格做重构。变更规格时说明语义差异，在 `scripts/formal/mutations.ts` 为错误实现写反例。只接受 `propext`、`Quot.sound` 与 `Classical.choice`，不得用 `sorry`、`admit` 或额外公理替代证明。
- `task formal:memory` 由 `proofs/Memory.lean` 直接读取索引和条目。条目与索引同改。核实事实时对照锚点代码。`proofs/Policy.lean` 的手写策略只接受已经判定的事实，不能据此声称解析、网络或宿主行为已验证。
- 每条独立规格、每个提取目标都要有可否证错误实现的变异用例。外部模板必须为空，Engine 只补充 `MailboxId` 的 `i64` 包装类型。新增模型需先审核语义和来源并接入 Lean 审计。
- `task formal:coverage BASE=HEAD` 检查根应用、各 crate 的生产 Rust 和构建脚本。`task formal:guard -- BASE HEAD` 比较提交中的规格、工具与决定。提取范围外的改动和基线变更须由其他维护者批准当前 PR 提交后重跑。报告已证范围、假设与未覆盖行为。
- 独立数学问题可向 `task formal:core` 的标准输入提交顶层 `theorem answer`，需要 Mathlib 时用 `task formal:math` 并显式导入相应模块。只运行可信 Lean 代码。
