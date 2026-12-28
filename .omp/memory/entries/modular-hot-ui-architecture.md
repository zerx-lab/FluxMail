---
id: modular-hot-ui-architecture
kind: preference
summary: UI 架构目标:页面与业务块低耦合、独立组合和替换;区分 TSX 扩展点与生产宿主的 .nshpkg 更新能力
anchors: [src/lib.rs, src/extensions.rs, src/bridge.rs, src/nav.rs, src/commands.rs, src/pages/mod.rs]
verified: 2026-12-14
---

## 结论
目标是让核心引擎与 Store 之外的页面与业务块独立可挂载、组合和替换。不能由模块导出推断所有内部控件已可替换,也不能由 TSX 测试推断生产宿主已支持包更新。

## 原因
NSH 的签名 `.nshpkg` 交付 TSX 和资源,不改编译进二进制的 Rust。0.9.0 的 `nsh/updater` 除整应用更新外还有 `checkForPackage`/`downloadPackage`,需打包 TSX 入口并信任 `updater.packages.roots`。`nsh-engine/src/updates.rs` 在下次启动验证、试运行,失败回退。不同于当前会话插槽变更和开发期 HMR。

## 如何应用
1. 新增 UI 功能必须封装为独立 `#[component]` 模块,状态只经 `use_store()` / `ensure_nav()` / `use_preferences()` / `use_extensions()` 上下文读取,禁止跨 `src/pages/*` 兄弟模块直接依赖私有内部函数。
2. 每个核心面板必须走 `Extensions::render_surface(SurfaceId, fallback)` 支持按面整块热替换,并在工具栏/边栏/页眉留好命名 `SlotId`(`Extensions::render_slot`),包裹 `catch_error` 故障隔离。
3. 导航(`Tab::Extension`)、设置分区(`SettingsSection::Extension`)、命令面板保持开放注册;新增模块同步注册到 `#[native_module("fluxmail/native")]`,协议调用走通用 `FluxMailStore` JSON `Query`/`Command`/`Event` 桥接。
4. RAII 令牌 `Drop` 可能在 `Core::drop`(无 reactive graph)下运行,注册表用 `thread_local!` 表 + `async_channel` 通知 `Signal` 版本号;组件内持有令牌用 `Rc<RefCell<Option<ExtensionToken>>>` 配合 `cleanup`,避免 `Stored` 在 `cleanup` 前已释放。
## 证据
用户明确要求以此理念重构现有 UI 并作为后续所有功能开发的长期准则。
