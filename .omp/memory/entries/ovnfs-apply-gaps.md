---
id: ovnfs-apply-gaps
kind: gotcha
summary: ovnfs apply 合并子代理 checkout 时可能漏掉重新生成的测试夹具(crypto smime 的 .key/.pem/.p12),解决冲突后不要再跑 apply(会把主区已改动重新标成冲突);合并后对 checkout 改过的目录 diff -rq 核对
anchors: [crates/fluxmail-crypto/tests/fixtures/smime]
verified: 2026-12-03
---
## 结论
- 2026-12-03 合并 crypto checkout:`ovnfs apply` 报告了源码合并与冲突,但 `tests/fixtures/smime` 下重新生成的证书、私钥与 PKCS#12 没有被带过来,19 个 S/MIME 测试因指纹不符失败。`rsync -a` 同步该目录后全部通过。
- 冲突解决后再执行 `ovnfs apply <name>` 不是"收尾":它会把主区里已解决的文件重新三方合并并打上冲突标记。用 `--dry-run` 能看到这一点。
- 子代理不能写 `/Users/zero/checkouts`(EACCES),跨代理笔记写到 `local://`。
## 如何应用
apply 并解决冲突后:对 checkout 改动过的目录执行 `diff -rq <checkout>/<dir> <dir>`,有差异就同步;确认无遗漏后直接 `ovnfs rm <name>`,不要再 apply。
## 证据
smime 夹具差异与修复后 `cargo nextest run -p fluxmail-crypto` 168/168 通过。
