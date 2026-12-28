---
id: ovnfs-apply-gaps
kind: gotcha
summary: ovnfs apply / 任务自动合并可能漏掉子代理新增或重新生成的非 .rs 文件(smime .key/.pem/.p12、oauth testdata/*.pem),解决冲突后不要再跑 apply;合并后对 checkout 改过的目录 diff -rq 核对
anchors: [crates/fluxmail-crypto/tests/fixtures/smime, crates/fluxmail-oauth/testdata]
verified: 2026-12-03
---
## 结论
- 2026-12-03 合并 crypto checkout:`ovnfs apply` 报告了源码合并与冲突,但 `crates/fluxmail-crypto/tests/fixtures/smime` 下重新生成的证书、私钥与 PKCS#12 没有被带过来,19 个 S/MIME 测试因指纹不符失败。`rsync -a` 同步该目录后全部通过。
- 冲突解决后再执行 `ovnfs apply <name>` 不是"收尾":它会把主区里已解决的文件重新三方合并并打上冲突标记。用 `--dry-run` 能看到这一点。
- 同日 OAuthRegistration 由任务工具自动合并("Applied patches: yes"):源码齐全,但新增的 `crates/fluxmail-oauth/testdata/*.pem` 没进主区,`include_str!` 编译失败;从 `/Users/zero/checkouts/omp-oauthregistration-*` 复制后通过。补丁类合并同样只带文本 diff。
- 子代理为过编译补的基线字段(如 `Vacation { seconds, fcc }`、`folders: &[]`)若写在结构体字面量的另一位置,`git apply --3way` 会无冲突地叠加成重复字段(E0062);合并后编译报错时删去后出现的那份。
- 子代理不能写 `/Users/zero/checkouts`(EACCES),跨代理笔记写到 `local://`。
## 如何应用
apply 并解决冲突后:对 checkout 改动过的目录执行 `diff -rq <checkout>/<dir> <dir>`,有差异就同步;确认无遗漏后直接 `ovnfs rm <name>`,不要再 apply。
## 证据
smime 夹具差异与修复后 `cargo nextest run -p fluxmail-crypto` 168/168 通过。
