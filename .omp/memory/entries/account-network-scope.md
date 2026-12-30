---
id: account-network-scope
kind: gotcha
summary: 账户自己的代理只对进入了作用域的线程生效：引擎里凡是替某账户连网的代码都要先 shared.network.enter(account)，新开的线程要重新进入；登录走 credentials::sign_in / sign_in_for，令牌被提前吊销时才会换新重试
anchors: [crates/fluxmail-net/src/network.rs, crates/fluxmail-net/src/scope.rs, crates/fluxmail-engine/src/driver/credentials.rs, crates/fluxmail-engine/src/driver/imap/listen.rs, crates/fluxmail-engine/src/engine/authorize.rs]
verified: 2026-12-27
---

## 结论
- `Network::enter` 返回的 `Scope` 是线程局部的，放手即失效。漏了它不会报错，连接只是悄悄改走应用的代理或直连。
- worker 的主线程已进入作用域；在调用线程上直接连网的命令和查询、额外的 IDLE 连接、OAuth 登录线程都要自己进入。
- HTTP 连接池也按作用域区分，否则一个账户会复用另一个账户代理上的连接。
- 新账户还没有自己的代理。它被拒的证书要按应用的路径去查，不能按主机名猜成另一个账户。
- 直接调用 `resolve` 再登录，会在令牌被提前吊销时失败；`sign_in` 只对早先留存的令牌重试一次。

## 如何应用
新增连网的 `Query`/`Command` 或线程时，先确认属于哪个账户并进入其作用域；测试用只监听本机回环的假代理，断言它收到了连接。

## 证据
2026-12-27 复审：试登录、Sieve、OAuth 登录、额外 IDLE、密钥查询、CardDAV 发现和证书查询都曾绕过账户代理。
