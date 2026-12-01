# 项目记忆协议

记忆在 `.omp/memory/`:`INDEX.md`(一行一条)+ `entries/<id>.md`(细节)。条目格式见 `INDEX.md` 头部;frontmatter 字段:`id`(=文件名,kebab-case)、`kind`、`summary`(与索引行同文)、`anchors`(行内列表,可空)、`verified`(YYYY-MM-DD)、`ttl_days`(缺省按 kind:preference 365、decision 180、constraint 120、gotcha 90、fact 60)。正文 ≤30 行:结论 / 原因 / 如何应用 / 证据。上限 40 条,一条一事。

## 读
主会话已带索引。子代理在相关时自行读 `.omp/memory/INDEX.md`。记忆只是线索:依赖前对照代码核实;与代码或用户冲突时以后者为准,并立即修正该记忆。

## 记住(发生当回合立刻写,不拖到会话结束)
- 用户的纠正与偏好。
- 带理由的决策。
- 失败后才发现的非显然坑。
- 代码里读不出的外部事实(NSH、工具链的怪癖)。

不记:能从代码/git 推出的、任务进度、密钥、一次性事项。

## 更新
被 `anchors` 覆盖的文件改动后,若记忆所述变了就改;重新核实后把 `verified` 改为今天。索引行与条目在同一次编辑内一起改。

## 忘记
错误、过时、被取代、或过期且无法重新核实 → 删除条目和索引行。不留「deprecated」墓碑,历史在 git。超上限时合并或淘汰价值最低者。

## 子代理
不写记忆。把值得记的候选写进最终输出,由主代理决定。

扩展 `.omp/extensions/fluxmail-memory` 会在会话开头报告健康问题、改动锚点文件时提醒;`/memory-health` 查看完整报告。
