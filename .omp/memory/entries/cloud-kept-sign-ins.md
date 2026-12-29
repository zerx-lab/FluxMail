---
id: cloud-kept-sign-ins
kind: decision
summary: Gmail/Outlook 登录全部走 FluxMailCloud 的一个网页客户端(用户选择只留一个，不要再加桌面客户端):开启同步的由服务端保管刷新令牌，其余免账号、令牌留本机;同步的授权在关闭同步、删云端配置时才吊销;浏览器须经本机回环带票据回来;Google 撤销一个令牌会撤掉整个项目的授权
anchors: [crates/fluxmail-oauth/src/cloud.rs, src/cloud.rs, src/store/cloud/sync.rs]
verified: 2026-12-29
---

- 用户比较过 Spark、FairEmail(端到端加密)和 Mailspring(只存本机)后选定 Spark 方式。不要改回端到端加密。
- 开启配置同步且该邮箱在同步范围内:服务端保管。其余(包括没有 FluxMail 账号和 `fluxmail-mcp`)走 `/signins`:网页客户端换令牌必须带密钥，所以每次刷新都经过服务端，但服务端不保存不记录。用户知道代价(服务端或到 Google 的线路故障时所有 Gmail 都收不了信)仍选合并。
- 免账号登录没有用户可绑定，靠服务端开始时发的 `key` 证明是同一个 App 来兑换；它不经过浏览器。
- 自己编译且带自己客户端的，服务不可用时退回本机登录。
- 钥匙串 `OAuthRefresh` 里的 `fluxmail-cloud:<id>` 是句柄。本机授权缺失或被拒时引擎问 `Authorizer::held`，所以新设备加账户后不用再登录。
- 早先在本机登录的账户不会自动迁移(刷新令牌绑定客户端)，需在同步页重新登录一次。
- 回环地址加一次性票据不能省:否则攻击者可发起登录、骗别人授权，从而占有其邮箱。
- 退出 FluxMail 账号后句柄仍在，重新登录同一账号即恢复。
- 移除未同步的账户会经服务端吊销；有 FluxMail 用户仍同步着同一邮箱时服务端不吊销，否则会连带撤掉他们的授权。
- 早先用桌面客户端登录的账户(只有开发版)在该客户端删除后须重新登录。

证据:用户在 2026-12-29 会话中的选择；`crates/fluxmail-oauth/src/cloud/tests.rs`、FluxMailCloud 的 `internal/server/mailboxes_test.go`；Google 控制台的发布状态。
