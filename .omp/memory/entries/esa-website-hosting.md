---
id: esa-website-hosting
kind: gotcha
summary: 官网在阿里云 ESA:运行时无 node:module 与全局 process，变量只从 fetch 的 env 传入;esa-cli 不发送 htmlHandling，页面须输出成 help.html;预览域名只读 production;静态文件的安全头与缓存头在 ESA 站点规则里，不在仓库
anchors: [website/vite.config.ts, website/esa.jsonc, website/esa/entry.js, website/esa/process.js]
verified: 2026-12-28
---
## 结论
- `vite build --mode esa` 才是 ESA 产物:Nitro `standard` 预设、`react-dom/server.edge` 别名、单文件输出。去掉任一项，函数会构建失败或全部返回 500。
- `exportConditions: ["workerd"]` 不能代替别名:它会把 h3/srvx 一起切到 Cloudflare 适配器并构建失败。
- ESA 默认把 `help/index.html` 跳到带斜杠的地址;esa-cli 1.0.14 忽略 `htmlHandling`，所以用 `autoSubfolderIndex: false`。
- `*.debug.er.aliyun-esa.net` 预览只读 production 环境，只发布 staging 时返回 582。
- 站点 `fluxmail.cn` 用免费版套餐(每账号 1 个)、NS 接入;证书由 ESA 绑定域名时自动申请并续期。静态页不经过 Nitro 的 `routeRules`，安全头与 `/assets/` 长缓存由站点的响应头规则 `security-headers`、`immutable-assets` 提供;规则操作要用 `add`，`modify` 对原本没有的头不起作用，而 `add` 不会让函数页出现重复的头。
## 如何应用
改 `routeRules` 里的响应头时，同步改 ESA 站点规则(`aliyun esa ListHttpResponseHeaderModificationRules`)。本机 DNS 是 Fake-IP，查真实解析用 DoH。
## 证据
2026-12-28 部署时在 ESA 本地运行时与真实节点上逐项实测。
