---
id: modular-hot-ui-architecture
kind: preference
summary: UI 模块化与热更新扩展架构:核心引擎协议之外每个页面与业务块都是只经上下文取状态的低耦合独立组件,经 Extensions 注册表与 fluxmail/native 导出支持 TSX/.nshpkg 热更新、插槽注入与面板替换
anchors: [src/lib.rs, src/extensions.rs, src/bridge.rs, src/nav.rs, src/commands.rs, src/pages/mod.rs]
verified: 2026-12-11
---

## 结论
核心引擎(`fluxmail-engine`/`fluxmail-proto`)与 `Store` 之外,所有 UI 模块保持最低耦合、独立可挂载、可被动态替换与插槽扩展,并通过 `#[native_module("fluxmail/native")]` 暴露给 TSX 与 `.nshpkg` 热更新包。

## 原因
NSH 原生二进制编译的 Rust 代码需整包升级,而 TSX bundle 可经 `nsh dev` 热重载(`__nsh_hot`)、`import()` 按需分片加载及 `nsh publish` 签名的 `.nshpkg`(`nsh_engine::updates` 带 10s trial 自动回滚)实现无线热更新与动态能力插入。只有每个 UI 单元不互相硬引用、不层层透传私有参数,才能在纯 Rust 默认壳与 TSX 热更新壳之间自由拼装或局部热替换。

## 如何应用
1. 新增 UI 功能必须封装为独立 `#[component]` 模块,状态只经 `use_store()` / `use_nav()` / `use_preferences()` / `use_extensions()` 上下文读取,禁止跨 `src/pages/*` 兄弟模块直接依赖私有内部函数。
2. 每个核心面板必须走 `Extensions::render_surface(SurfaceId, fallback)` 支持按面整块热替换,并在工具栏/边栏/页眉留好命名 `SlotId`(`Extensions::render_slot`),包裹 `catch_error` 故障隔离。
3. 导航(`Tab::Extension`)、设置分区(`SettingsSection::Extension`)、命令面板保持开放注册;新增模块同步注册到 `#[native_module("fluxmail/native")]`,协议调用走通用 `FluxMailStore` JSON `Query`/`Command`/`Event` 桥接。
4. RAII 令牌 `Drop` 可能在 `Core::drop`(无 reactive graph)下运行,注册表用 `thread_local!` 表 + `async_channel` 通知 `Signal` 版本号;组件内持有令牌用 `Rc<RefCell<Option<ExtensionToken>>>` 配合 `cleanup`,避免 `Stored` 在 `cleanup` 前已释放。
## 证据
用户明确要求以此理念重构现有 UI 并作为后续所有功能开发的长期准则。
