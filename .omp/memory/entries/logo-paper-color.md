---
id: logo-paper-color
kind: preference
summary: FluxMail 视觉偏好为纸白与石墨灰、细分隔、对齐的列表和局部身份色，标志白色折面避免薄荷绿;桌面控件高度须与内容相称，不留偏高的条带
anchors: [assets/FluxMail.icon/Assets/returns.svg, theme.json, DESIGN.md, src/ui/tokens.rs]
verified: 2026-12-19
---
用户指出蓝底白色 M 两侧的青绿渐变看起来像变质。后续调色避免在纸白和背景蓝之间加入薄荷绿，尤其注意两侧末端。

用户以浅色工单、应用配置、客户详情和暗色日历四张图为审美参考。后续视觉调整重视边距、边框轻重、明暗层级和列表内容的对齐，保留少量彩色身份标识和状态提示。

2026-12-19 用户指出命令面板输入条、活动栏写信方块、账户列和侧边栏行"高度很高但搭配的组件很精致"。桌面按紧凑档:侧边栏行与搜索框取 `control_height()`(28),活动栏 56 宽 / 36 方格，写信 32;同一工具栏只用一个 `ButtonSize`(`menu_button`、`filter_bar` 带 size 参数)。新控件先对齐这些尺寸，不单独加高。
