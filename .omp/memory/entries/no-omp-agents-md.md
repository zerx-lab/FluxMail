---
id: no-omp-agents-md
kind: gotcha
summary: 不要创建 .omp/AGENTS.md:它与根 AGENTS.md 同深度,native 优先级更高,会把根 AGENTS.md 整个顶掉
anchors: [.omp]
verified: 2026-12-01
ttl_days: 90
---

## 结论
`.omp/` 下禁止出现 `AGENTS.md`。项目约定与说明只放根目录 `AGENTS.md`;`.omp/` 只放 `RULES.md`、`extensions/`、`memory/`。

## 原因
omp 按「每个深度只保留一个项目上下文文件」去重。`.omp/AGENTS.md`(native,优先级 100)与根 `AGENTS.md`(agents-md,优先级 10)同属 depth 0,native 胜出,根 `AGENTS.md` 不再注入。

## 如何应用
需要 omp 专属规则 → 写进 `.omp/RULES.md`(粘性规则,子代理也能收到)。需要自动加载的长文 → 在根 `AGENTS.md` 里用 `@path` 导入。

## 证据
omp 文档 context-files.md 的「Load order and shadowing」与「Worked shadowing example」。
