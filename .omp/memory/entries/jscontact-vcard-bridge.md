---
id: jscontact-vcard-bridge
kind: gotcha
summary: JMAP 联系人经 vCard 桥接:VCard::new 只有全名时会猜 N 拆分,回写 JSContact 须区分猜测与真实编辑;ContactCard state 整账户共享,增量要按 addressBookIds 自行过滤
anchors: [crates/fluxmail-jmap/src/jscontact.rs, crates/fluxmail-jmap/src/contacts.rs, crates/fluxmail-engine/src/vcard.rs]
verified: 2026-12-03
---

## 结论
- JMAP 联系人会话不交换 `ContactFields`,而是在 jmap 驱动里 vCard ⇄ JSContact 互转,让 CardDAV、同步编排、存储和 etag 概念保持一套。
- `VCard::new` 在只有全名时会自己生成 `N` 拆分。`jscontact::patch` 发现服务端卡没有结构化姓名、全名未变且拆分等于猜测结果时,不当作姓名编辑;否则一次无改动上传也会往服务端加 given 组件。
- `ContactCard` 的 state 是整账户共享的,不是按通讯录;增量 `changes` 要按 `addressBookIds` 自行过滤。href 是卡片 id,book 的 href 是 `{id}/`,etag 是内容哈希(与键顺序无关)。

## 如何应用
改 vCard 生成或 JSContact 映射时保留"猜测的 N 不算编辑"这条;新增按通讯录的增量逻辑时别信 state 只属于一个 book。

## 证据
2026-12-03 JmapContacts 切片实现与 `fluxmail-jmap/src/tests/fake/contacts.rs` 假服务器测试。
