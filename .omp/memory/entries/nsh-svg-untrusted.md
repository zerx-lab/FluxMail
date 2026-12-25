---
id: nsh-svg-untrusted
kind: gotcha
summary: NSH 0.11.0 在应用进程内画 SVG,按字节识别(不看文件名与 MIME,含 svgz);三个 mask/pattern 互相引用或嵌套过深会撑爆 512 KB 工作线程栈,直接终止应用。陌生人的 SVG 只画 fluxmail_engine::drawable_svg 给出的抄写件,或在锁死的 WebView 里以 <img> 显示;text_view 的 Markdown 默认加载远程图片,附件须设 images: false
anchors: [crates/fluxmail-engine/src/svg.rs, crates/fluxmail-mailauth/src/bimi.rs, src/ui/attachment_viewer.rs, src/attachment_preview.rs]
verified: 2026-12-25
---

## 结论
- `ImageSrc::svg_markup`、`image(data:…)`、`image(file:…)` 都走 `nsh-core/src/svg`(usvg + resvg)。栈溢出是 SIGABRT,`catch_unwind` 接不住。
- NSH 自带限额(100 万次访问、1024 层)挡不住跨类型的循环引用,也不限 `feTurbulence numOctaves`、小半径模糊和极短虚线的耗时。
- 品牌标志与图标会存库,每次启动都画:一个坏文件就是启动即崩。

## 如何应用
- 自动显示的(BIMI 标志、网站图标):存和画的都是 `drawable_svg` 的抄写件,不是原文件。检查原文件的做法两轮复审都被绕过;抄写件只含认得的元素与属性,引用在写出前解析完。
- 开销在 `svg/cost.rs` 里按 usvg 的结果计量,权重来自发布构建实测,放宽前重新测量。usvg 解析时就按文件自身尺寸给每条描边求轮廓,坐标到 1e6 时一条曲线能产生上百万个点,所以先解析一份去掉描边的。
- 用户点开的(附件):`render_svg_stage` 用 WebView 显示,不套图标的体积限额。
- 声明为图片的附件先查 `may_be_svg`,联系人照片只收 PNG/JPEG 字节(`photo_type`)。

## 证据
- 2026-12-25 实测(512 KB 栈):三个 mask 或 pattern 成环、mask 与 pattern 互指均 SIGABRT;嵌套 `<svg>` 100 层可画,200 层 SIGABRT。
- 发布构建:小半径模糊每个约 400 ms,普通形状约 0.1 ms。
