# FluxMail 设计说明

本文记录 App 层(`src/`)的分层、设计令牌、动效令牌、`ui` 控件、窗口外壳(标题栏、主题、语言、玻璃),
以及各页面的动效清单。引擎与协议见 `crates/`;架构总览见 `AGENTS.md`。

## 1. 分层与数据流

```
crates/fluxmail-proto   线协议:Query / Response / Command / Event / Failure(wasm32 可编译)
crates/fluxmail-engine  引擎:Engine::query / execute / subscribe,每个已配置账户一个 IMAP 同步线程(支持时另有 IDLE 线程);Storage / Secrets / Connector / Discovery trait
crates/fluxmail-store-sqlite  SeaORM(sea-orm-sync)实现的 Storage:只增迁移 + debug 下 schema sync
crates/fluxmail-imap   IMAP 实现的 Connector(TLS / STARTTLS)
crates/fluxmail-autoconfig  服务器设置发现(内置预设 + Mozilla autoconfig)

src/backend/   Backend trait(协议级,与传输无关)+ LocalBackend(进程内引擎)+ Keychain(系统钥匙串里的账户密码)
src/store/     Store:唯一的共享状态所有者(signal 私有);Preferences:外观与语言偏好;ColumnLayout:桌面分栏宽度(均存本机 NSH storage)
src/ui/        令牌、主题分层、标题栏、窗口玻璃、工作台外壳(标签条、活动栏、状态栏)与带样式的控件(nsh_base 行为 + theme() 颜色)
src/pages/     页面:桌面工作台(邮件 / 联系人 / 设置标签)、邮件分栏、欢迎、设置(账户 / 外观分区)、添加账户对话框;只用 ui 控件,只经 Store / Preferences 读写
src/commands.rs 命令表:命令面板与快捷键共用的每个动作(标题、分组、快捷键、是否可用、执行)
src/i18n.rs    locales/ 编进二进制的翻译表与 tr();src/nav.rs 工作台打开的标签与当前标签、当前邮箱、紧凑时显示哪几栏、设置分区、添加账户对话框与命令面板是否打开
src/lib.rs     App:打开默认 backend,加载偏好并应用到界面,按 Store 状态切换主窗口内容(状态 / 桌面工作台 / 手机与平板的欢迎或邮件)
```

- 页面 → `Store::add_account / remove_account`(命令)→ `Backend::send` → 引擎。
- 引擎 → `Event` → `Backend::subscribe` → `Store` 的事件循环 → signal → 页面。
- **事件是改列表的唯一通道。** 命令返回 `Ok` 只表示引擎接受;列表在事件到达时才变,不做乐观更新。
  这样同一引擎的多个客户端(以后的远程客户端)都收敛到引擎持有的状态。
- 启动顺序:先 `subscribe`,再取 `Query::Accounts` 快照。快照已包含的事件会重放,`apply` 幂等
  (`AccountAdded` 按 id 覆盖,`AccountRemoved` 按 id 过滤),后到的事件覆盖先到的。
- `Backend` 的 future 是 `!Send` 的 `BoxFuture`(NSH 任务与 wasm future 都不要求 `Send`),且不借用
  backend,因此任务可以比发起调用的页面活得更久。
- `LocalBackend` 持有 `Arc<Engine>`,在 `<数据目录>/fluxmail.sqlite` 打开 `SqliteStorage`;
  每次引擎调用经 nsh `blocking` 跑在阻塞线程上,`JoinError` 映射为 `FailureKind::Internal`。
  没有数据目录的平台得到 `Unavailable`,不会把邮件存到别处。
- wasm32:`src/backend/mod.rs` 只有一条 `compile_error!`,说明 Web 构建需要走 WebSocket 的远程
  backend。远程 backend 实现同一 trait、收发同一组协议枚举,UI、Store、页面不改。
- 失败是状态,不是 panic:打开 backend 或取快照失败 → `Load::Failed(Failure)`,页面显示错误态和
  “Try again”;重试由 Store 的长任务持有(请求页面发出后,页面会随状态变回 Loading 被卸载,
  任务若属于页面就会随之取消)。事件流中断同样落入 `Failed`。

## 2. 设计令牌

颜色全部来自 `theme()` 语义色,`src/` 内没有任何原始颜色值。主题分两层:`theme.json`(`nsh.json` `"theme"`,
shadcn `cssVars`，定义浅深表面、文字、控件色和圆角)叠在 NSH 默认主题上。`themes/<palette>.json` 只覆盖强调色相关令牌
(`primary`、`primary-foreground`、`ring`、`sidebar-*`,light / dark 各一份),由 `ui::theme::app_theme` 逐对象合并后
`set_tokens`。新语义色先写进 `theme.json`,再用 `theme().color("name")`。

桌面标题栏、活动栏、侧栏、列表和设置各自只绘制一层背景，避免叠加不透明度。阅读栏始终使用实色 `card`，
确保正文对比度。栏间用发丝线分隔。

| 角色 | 令牌 | 用在 |
|---|---|---|
| 页面底 / 文字 | `background` / `foreground` | 内容栏、页头、标题、选中的标签条标签 |
| 侧边栏 / 外壳 | `sidebar`、`sidebar_foreground`、`sidebar_accent`(选中底)、`sidebar_primary`(图标) | 邮件侧边栏、设置分区栏、标题栏、活动栏、状态栏 |
| 卡片 | `card` / `border` | 欢迎页的选择卡片 |
| 浮层 | `popover` / `popover_foreground` | 对话框、命令面板、菜单、提示 |
| 遮罩 | `scrim`(浅色黑 × 0.32,深色黑 × 0.6:两种外观都压暗窗口) | 对话框背后的窗口 |
| 列表行 | `card` / `card_foreground` | 行底与行标题 |
| 次要信息 | `muted_foreground` | 地址行、占位符、说明、快捷键、未选中的标签与活动栏图标 |
| 主操作 | `primary` / `primary_foreground` | Add 按钮;账户头像(`primary` × 0.12 底) |
| 悬停洗色 | `accent` | Outline / Ghost 按钮、菜单行、面板高亮行 |
| 破坏性与错误 | `destructive` | Remove 文字与色调、行内错误文字 |
| 边界 | `border`、`input`、`ring` | 列表行间的内缩分隔线、外壳发丝线、输入框 / 按钮边框、键盘焦点环 |

| 尺寸令牌 | 值 | 说明 |
|---|---|---|
| 圆角 | `theme().radius`(0.625rem) | 按钮、输入框、列表容器、状态面板共用一档 |
| 控件最小高度 | 指针 28pt / 触屏 44pt(Android 48dp) | `tokens::control_height()`,触屏取 `touch_target()`;文字变大时控件随内容变高 |
| 页面内边距 `GUTTER` | 16pt | 页面、页头、栏内容 |
| 内容最大宽度 | 560pt | 宽窗口下的阅读栏(设置) |
| 欢迎栏最大宽度 `WELCOME_MAX_WIDTH` | 400pt | 欢迎页的问候与选择 |
| 占位说明最大宽度 `PLACEHOLDER_MAX_WIDTH` | 280pt | 空栏的说明文字换行宽度 |
| 欢迎图标 `HERO_TILE` | 56pt | 欢迎页顶部的彩色应用图标，不随强调色变化 |
| 标题栏高 `TITLE_BAR_HEIGHT` | 40pt | 工作台标题栏(标签条 + 搜索),系统窗口按钮在其中垂直居中 |
| 活动栏 `ACTIVITY_BAR_WIDTH` / `ACTIVITY_ITEM` | 48pt / 36pt | 活动栏宽与每个位置的方块 |
| 状态栏高 `STATUS_BAR_HEIGHT` | 24pt | 一行 `text_xs` |
| 标签 `TAB_HEIGHT` / `TAB_MAX_WIDTH` | 28pt / 200pt | 标签条的标签,超宽截断 |
| 搜索按钮最大宽 `SEARCH_MAX_WIDTH` | 320pt | 标题栏右侧打开命令面板的按钮 |
| 主窗口最小尺寸 | 900 × 560pt | 活动栏 + 侧边栏 + 邮件列表 + 阅读栏都放得下;之后按上次的大小、位置与模式打开 |
| 分栏初始宽度 `SIDEBAR_WIDTH` / `LIST_WIDTH` | 260pt / 340pt | 桌面侧边栏与邮件列表首次打开的宽度;用户拖动后记住 |
| 设置分区栏 `SETTINGS_NAV_WIDTH` | 220pt | 设置标签左侧的分区列表 |
| 对话框 `DIALOG_WIDTH` / `PALETTE_WIDTH` | 440pt / 560pt | 添加账户对话框;命令面板(列表最高 `PALETTE_LIST_HEIGHT` 360pt 后滚动) |
| 通知最大宽度 | 400pt | 桌面右下角，窄屏收至安全区内两侧各 16pt |
| 头像 `AVATAR_SIZE` | 24pt | 侧边栏与账户设置中的账户行 |
| 焦点环宽度 | 2pt | 画在边框外侧,`focus_visible` |
| 分隔线 | 1pt | 列表行之间、外壳之间的发丝线 |

间距沿用 NSH 的 4pt 步进:标签与控件 `gap_1`(4);标签与 “Optional” `gap_2`(8);行内元素与分区标题到内容 `gap_3`(12);
表单字段组 `gap_4`(16);分区之间 `gap_6`(24)。字号:设置分区标题 `text_2xl`、对话框标题 `text_lg`、页标题 `text_lg`,均半粗;分区标题
默认字号 + 半粗;控件、行与说明 `text_sm`;“Optional”、快捷键、侧边栏分组标题、状态栏 `text_xs`。

按钮尺寸(`ButtonSize`):`Xs` 20pt(标签内的关闭、状态栏)、`Sm` 26pt(标题栏、侧边栏分组标题的动作、对话框关闭)、`Md` 为控件高度。
`Xs` / `Sm` 是指针尺寸:触屏上按钮一律按控件高度绘制。按钮不窄于自身高度。`Inset` 在所有平台都是 20pt(收件人与附件标签内的移除按钮)。

触控目标 `touch_target()`:iOS 44pt / Android 48dp。画得比它小的控件(`Inset` 按钮、分段选项、筛选药丸、附件下载、快速回复发送)用 `touch_slop()` 把按压范围四边补足。
排成一条的图标命令(阅读栏工具组、格式栏)在触屏上画 36pt(`strip_button()`),只在上下补足(`touch_slop_across()`),左右相邻的命令互不抢按压。

小控件、标签与菜单行用半档圆角 `small_radius()`(主题圆角的一半)。

## 3. 动效令牌

定义在 `src/ui/motion.rs`,控件里不写裸数字。只声明已被使用的令牌。

| 令牌 | 值 | 用在 |
|---|---|---|
| `INSTANT_MS` | 120ms | 输入框边框 / 焦点环、菜单触发器的颜色变化;提示出现 |
| `FAST_MS` | 180ms | 按钮按压与状态、行内错误出现、错误态出现、新标签淡入、菜单与提示开合 |
| `BASE_MS` | 240ms | 主窗口表面切换、桌面邮箱侧栏开合、移动端设置分区、对话框遮罩淡入、添加账户步骤滑入 |
| `SLOW_MS` | 360ms | 欢迎内容和对话框面板入场 |
| `SOFT_SETTLE` | cubic-bezier(0.22, 1, 0.36, 1) | 按压与到位的减速曲线 |
| `RISE_SM` | 4pt | 错误信息上浮;菜单与提示从触发器一侧滑出 |
| `RISE_MD` | 8pt | 列表行上浮、对话框面板上浮 |
| `SLIDE_LG` | 16pt | 添加账户的下一步从末端、上一步从起始端滑入 |
| `PRESS_SCALE` / `PRESS_SCALE_ICON` | 0.97 / 0.95 | 按钮按下;仅图标的小按钮按得更深 |
| `ENTER_SCALE` | 0.97 | 对话框面板与菜单从这一比例长到原大 |
| 行波 | 每项晚 50ms | 移动端欢迎页的问候与添加方式依次出现 |

减少动效:`Motion::play / entering` 在系统要求减少动效时直接落到终点;按钮的过渡与按压缩放、菜单的开合过渡、
加载旋转弧与柔和外环脉冲、添加账户的步骤滑入在创建时读取 `reduce_motion()`,开启时不挂载。

## 4. 控件(`src/ui/`)

页面只从 `ui` 取控件,不直接用 `nsh_base` 的控件,不写颜色、圆角或字号。

| 控件 | 说明 |
|---|---|
| `button(Variant, label)` | `Primary`(表单的默认提交)、`Outline`(普通动作)、`Danger`(破坏性:destructive 文字 + 10% / 20% / 40% 色调)、`Ghost`(页头动作:悬停才有底色)、`Subtle`(状态栏:Ghost + `muted_foreground` 内容)。休息 / 悬停 / 按下 / 焦点环 / 禁用(`DISABLED_OPACITY` 0.5)齐全;调用方加 `on_press`、`busy`、`disabled`、`accessibility_label` 与布局。`sized_icon_button` / `sized_icon_label_button` 按 `ButtonSize` 取高度、图标与字号 |
| `search_button(label, keys)` / `option_button(icon, title, detail)` | 标题栏里形如输入框的命令面板入口(放大镜 + 文字 + 快捷键);通向下一步的整行选项(图标底块 + 标题 + 说明 + 箭头) |
| `kbd(keys)` | 快捷键,按平台书写(`⌘K` / `Ctrl+K`),`text_xs`、等宽数字、`muted_foreground` |
| `modal(name, width, placement, on_close, content)` / `dialog_header(title, on_close)` / `dialog_body()` / `dialog_footer(content)` | 窗口内的对话框:`nsh_base` 的 `dialog`(`ModalAnimation::None`,动效由应用画);遮罩淡入、面板上浮并从 `ENTER_SCALE` 长大;Escape 与按遮罩运行 `on_close`。`Center`(短表单)、`Top`(命令面板,向下生长)或 `Fill`(占满窗口,留出安全区并停在键盘之上,无圆角:手机上的写信)。页头为标题(`role=header`)+ 关闭按钮;正文与页头标题、页脚同一条 20pt 起始边;页脚是正文滚动时留在原位的一条(发丝线 + `muted` × 32% 底),放表单错误与提交动作 |
| `palette(name, placeholder, empty, items, on_select, on_close)` / `PaletteItem` | 命令面板:`nsh_base` 的 `command` 放在 `Top` 对话框里;输入即过滤,方向键移动高亮(`focus:bg-accent` 类),Return 执行,行尾显示快捷键,当前主题打勾;选中后先关闭再执行 |
| `menu(trigger, opens_up)` / `menu_trigger(size, icon, name)` / `menu_item` / `check_menu_item` / `danger_menu_item` / `menu_separator` | 弹出菜单:共用浮层表面,从触发器一侧滑出并长大(`popup_away` + `popup_motion`);行有固定图标槽,单选行为 `MenuItemRadio` 带对勾;触发器打开时保持洗色(`expanded_style`)。手机与紧凑宽度的平板上,菜单是贴在屏幕底边的面板(`nsh_base` 的 sheet):只圆顶部两角(两倍主题圆角),底部留出安全区,其后是 `scrim` 遮罩 |
| `tip(label, placement)` | 指针停留或键盘聚焦后出现的提示(仅图标控件的名称),从触发器一侧滑出 |
| `avatar(name)` | 账户头像:有图用图,否则名字首字母放在 `primary` 淡底圆上;对屏幕阅读器隐藏 |
| `text_field(label_key, value)` / `field_row(main, aside)` | 可见标签在上,受控输入;`.optional()`、`.placeholder(key)`、`.email()`(邮箱键盘、不自动大写 / 纠正)、`.on_edit()`、`.on_submit()`。输入框的无障碍名称就是标签。`field_row` 把两个输入框排成一行:主输入框占满,短值(端口)守 `SHORT_FIELD_WIDTH` 112pt 的行尾列 |
| `caption(text)` | 一组控件的可见标签(与 `text_field` 的标签同款) |
| `inline_error(message)` | 控件下方的错误句,`role=Alert`,上浮 4pt 淡入 |
| `list` / `list_row` / `list_status` | 账户共用一个圆角卡片表面；每行分为顶部身份区（服务商图标、名称/地址靠左，同步状态靠右）与底部整宽操作栏（同步频率与服务器设置靠左，移除按钮靠右）；相邻两行之间绘制内缩分隔线。 |
| `empty_state` / `loading_state` / `loading_banner` / `error_state` / `note` | 空、居中加载(`busy`,柔底圆盘 + 旋转弧 + 柔和扩散光圈)、行内紧凑加载条、失败(`destructive` 警示字形、标题 `Alert`、说明、恢复按钮);`note` 说明某功能为何不提供 |
| 错误通知 | 应用窗口和当前对话框共用通知队列。桌面右下角，手机在键盘与安全区上方。一次显示一条，按到达顺序查看；关闭按钮可用键盘操作，通知由屏幕阅读器播报，不主动移动焦点。通知不占用 Escape:它不持有焦点，Escape 留给正在使用的命令面板、对话框与搜索框。 |
| `confirm_destructive(title, consequence, action)` | 平台 AlertDialog:取消 + 破坏性动作;只有该动作返回 `true` |
| `choice(label_key, options, selected, on_select)` / `option(value, key).swatch(color)` | 分段单选:`radio_group`,一个 Tab 停靠点,方向键移动并选中;选中项为 `background` 底 + 阴影,可带色块。`.disabled()` 整组禁用 |
| `switch_row(label, hint, checked, on_change)` | 整行可按的开关:标签 + 可选说明在前,开关在行尾;无障碍名称只用标签,说明作为 hint |
| `slider_row(label, (min, max, step), value, shown, on_change)` | 标签与当前值在上、滑杆在下;方向键步进,Page Up / Down 大步,Home / End 到两端。`.disabled()` |
| `page(title).back(..).content(..)` / `reading_column(content)` / `section(title, content)` | 叠在导航栈上的页面(手机 / 平板的设置):`nav_page` 外壳(iOS / Android 用系统页头,桌面与 Web 用应用页头,含返回)+ 居中滚动栏;页面与系统页头同用 `background`(不沿用系统的页面底色,iOS 深色下那是纯黑);分区标题为 `role=header` |
| `columns` | 邮件三栏。桌面可收起邮箱侧栏，拖动分隔手柄可调整侧栏和邮件列表宽度，再次展开时恢复侧栏宽度；侧栏边缘的手柄只在悬停时显示握柄，列表与阅读栏之间的手柄画发丝线(`render_handle`)。其他平台使用 `split_view`，紧凑宽度下一次显示一栏。 |
| `pane(surface, title).subtitle(..).actions(..).back(..).footer(..).untitled().over(..).content(..)` | 桌面 `Sidebar` 为浮动面板(见第 2 节);`Mailbox` 页头无分隔线:标题 `text_base` 半粗与行尾动作共用一条中线,副标题 `text_xs`;`Content` 页头带发丝线;`Reader` 使用实色。其他平台由导航栈显示系统页头，`over` 可推入叠加页;系统页头已有标题与返回,栏内页头不重复它们:`Mailbox` 只留副标题(`text_sm`)与行尾动作,`Content` 没有副标题和动作时整条省略。系统页头取所在栏的表面色,标题与按钮取 `foreground`(`system_header`),页头与栏内容读作同一张纸。 |
| `nav_columns(side, main)` | 工作台标签内的固定两栏(设置):左侧 `SETTINGS_NAV_WIDTH` 宽的侧边栏表面,右侧内容表面 |
| `sidebar_heading(title, action)` | 侧边栏分组标题:`text_xs` 半粗、`muted_foreground`、`role=header`,末尾可放一个小动作或菜单;每个账户以自己的名字作分组标题,行尾是账户菜单 |
| `tab_list(variant, label, items, selected, on_select)` / `tab_item(value, icon, key).badge(..)` | `nsh_base` 的 Tabs:一个 Tab 停靠点,方向键移动并选中;一块选中底色原生弹簧滑到当前项(减少动效时直接到位)。`Sidebar`(整行 32pt,图标恒为 `sidebar_primary`,行尾未读数 `text_xs` 等宽数字)与 `Segmented`(居中分段) |
| `sidebar_row(icon, label, selected).badge(..)` | 侧边栏里可按、但不属于 Tabs 组的行(账户文件夹、添加账户):与 `Sidebar` Tabs 行同高、同内边距、同图标槽与圆角,选中为 `sidebar_accent` 底 |
| `message_row(MessageRowData, selected, separated)` | 邮件列表行:主题圆角,左右内缩 8pt;起始 16pt 槽放未读圆点(`primary`,8pt),发件人(半粗)与日期(`text_xs` 等宽数字,今天显示时间、昨天、今年月日、更早完整日期,按系统时区与时制)一行,主题(未读时中粗)与附件 / 星标(`star`)图标一行,预览两行 `muted_foreground`。悬停 `foreground` × 4% 洗色,按下 × 8%;选中为 `selection` 底(主题未设时 `primary` × 22%),悬停不覆盖选中。行间内缩分隔线从文字起点到行尾内边距,与选中行相邻时隐藏。圆点与星标只是视觉,读状态作为行的无障碍值播报 |
| `search_field(label, value, clearable, on_submit, on_clear)` | 列表顶部的搜索框:无可见标签(无障碍名称为标签,占位符同文),`foreground` × 5% 底、主题圆角、前置放大镜,获得焦点时整框焦点环;有内容或正在搜索时行尾淡入圆形清除按钮;Return 提交 |
| `header_button(icon, name, spinning)` | 列页头的圆形 Ghost 图标按钮(26pt,触屏为控件高度)。选择邮件、布局、同步、发件箱、写邮件按平台共用一个 `toolbar_group` 胶囊；桌面带提示；`spinning` 时图标旋转(减少动效时不转) |
| `toolbar_group()` / `toolbar_button(glyph, name)` | 阅读栏工具栏靠左，窄栏按胶囊组换行。回复 / 转发；绿色归档 / 移动 / 红色删除；读状态 / 星标；橙色垃圾邮件与钓鱼邮件举报 / 查看邮件原文。不支持的垃圾邮件操作隐藏；废纸篓内删除须确认。图标按钮带提示、焦点环和无障碍名称。 |
| `envelope(subject, sender, address, date, fields)` / `envelope_fields(fields)` / `message(envelope, body)` | 阅读栏:主题 `text_2xl` 半粗在上;36pt 头像 + 发件人名(半粗)/ 地址,日期在行尾;一行放不下时日期换到下一行,仍放不下则地址换到名字下方,各自截断而不互相覆盖。收件人等字段(`text_xs`)排成两列网格,字段名一列取最宽者,各语言下值都从同一条边起;正文 `text_base`、1.6 倍行高,栏宽最大 `READING_MAX_WIDTH` 720pt 居中,左右 32pt |
| `phishing_banner()` / `remote_content_banner(..)` / `attachments_section(..)` / `attachment_card(..)` / `html_body(..)` / `link_hover_bar(..)` / `link_confirm_dialog(..)` / `attachment_preview_dialog(..)` | 阅读栏内容安全与附件区:钓鱼警告横幅(`destructive` 淡底)、远程内容拦截横幅(`muted` 底 + 仅本次显示 / 始终允许发件人)、附件卡片网格(按类型着色图标 + 清洗后文件名 + 等宽大小 + 风险标签 + 预览与下载动作;卡片一律 248pt 宽,手机上一行一张并占满整行)、沙盒 HTML WebView(严格 CSP `script-src 'none'` + 仅 HTTPS 远程图 + `fluxmail-cid://` 内联图 + 自动高度 + 链接拦截;被拦截的远程图(`BLOCKED_IMAGE_SRC`)邮件给了高度就保留占位,没给就不占位)、悬停链接预览胶囊、可疑链接二次确认框及应用内图片/文本附件预览框 |
| `splash(content, over)` / `centered_panel(content)` / `hero(title, lead, animate)` / `card(content)` | 没有分栏时的整窗(标题栏 + 居中栏;桌面普通列,其他平台导航栈的一页,`over` 叠在其上);工作台标签里的同款居中栏;顶部应用图标与问候;带边框阴影的卡片 |
| `pane_placeholder(icon, title, hint)` | 空栏的字形、标题和说明居中，切页时立即可读 |
| `icon(icon, size)` / `icon_button(icon, name)` / `icon_label_button(variant, icon, text)` | Lucide 线性图标(ISC),`currentColor` 随文字色(实心星标为填充版);四档 `Sm` 14 / `Md` 16 / `Nav` 20 / `Lg` 28pt;图标对屏幕阅读器隐藏,名称在所属控件上 |
| `titlebar()` | 无分栏窗口(状态、手机与平板的欢迎)的自绘标题栏(见第 6 节) |
| `window_titlebar(start, end)` / `tab_strip(name, items, selected, on_select, on_close)` / `activity_bar(name, top, bottom, selected, on_select)` / `status_bar(start, end)` | 工作台外壳(仅桌面):40pt 标题栏(避开系统窗口按钮,其余区域拖动窗口,全屏时保留);标签条(一个 Tab 停靠点,方向键移动并显示,选中底为 `background` + 阴影原生滑动,可关闭的标签末尾有 `Close <标签>`,新标签淡入;空间不足时以内容命名的标签(草稿主题)先收窄并截断,到 `TAB_MIN_WIDTH` 后固定文案的标签才让宽;只有以内容命名的标签带提示,读出完整标题);活动栏(纵向 Tabs,位置为图标 + 提示,选中图标为 `sidebar_primary`,选中底滑动);状态栏(两端各一组小控件)。三者都是 `sidebar` 色 × 玻璃不透明度,与内容之间一条发丝线 |

控件展示页(gallery)等真有需要时再建,避免只为展示而存在的代码。

## 5. 主窗口、工作台与设置

主窗口内容随 `Store::load()` 切换,只在切换到另一种表面时重建(交叉淡入 `BASE_MS`):

- **状态**(Loading / Failed):整窗居中,`Opening your accounts…`(脉冲,`busy`)或
  `Couldn’t open your accounts` + 具体原因 + `Try again`。
- **工作台**(Ready,桌面),参考 VS Code 的工作台 + Gmail 的邮件布局:

```
┌ 标题栏:[● ● ●] [✉ Mail][⚙ Settings ×] ……拖动区……      [🔍 Search commands  ⌘K] ┐
├────┬──────────────────────────────────────────────────────────────────────────┤
│活动│ 当前标签的内容                                                           │
│ 栏 │  邮件:侧边栏(邮箱 / 账户)│ 邮件列表 │ 阅读栏                            │
│ ✉  │  通讯录与分组 │ 搜索、联系人列表 │ 名片、联系方式、往来邮件              │
│ 👥 │  设置:分区栏 │ 分区内容                                                  │
│ ⚙  │                                                                          │
├────┴──────────────────────────────────────────────────────────────────────────┤
│ 状态栏:[👤 1 account]                                                 [主题 ▾] │
└───────────────────────────────────────────────────────────────────────────────┘
```

  - **标签**(`nav::Tab`):`Mail` 常驻第一、不可关闭;`Contacts`、`Settings` 按需打开,追加到标签条末尾,可关闭。
    关闭当前标签显示它前面的一个。活动栏与标签条显示同一个当前标签。新增一种标签 = `Tab` 加一个变体 + 工作台 `body` 加一个分支。
  - **邮件标签**:无账户时是欢迎(居中栏);有账户时 `ui::columns` 三栏:侧边栏(`Mailboxes` 分组:收件箱、草稿、已发送、归档、垃圾邮件、废纸篓,行尾未读数;
    随后每个账户一个分组:标题为账户名，行尾菜单 `Account settings`、`Remove`;其下是该账户的服务器文件夹，按用途排序(收件箱、草稿、已发送、
    归档、所有邮件、垃圾邮件、废纸篓，其余按路径),用途文件夹显示本地化名称;最后一行 `Add account`)、
    邮件列表页头显示当前邮箱与范围，右侧按钮组的圆圈勾选图标进入多选。多选栏左侧放“全选 / 取消全选”、数量和操作图标，右侧放“完成”。空间不足时操作图标在左侧换行。阅读栏包含工具栏按钮组、信头和正文。
    邮件列表按时间加载，同步时同步按钮的图标旋转。阅读栏优先显示安全 HTML，不可用时回退到纯文本。查看邮件原文单独打开只读对话框，可复制原文、导出完整 .eml，不改变正文或快速回复。
    手机从列表进入阅读栏，返回时保留邮箱。手机上写信占满整个窗口(`ModalPlacement::Fill`)，平板在居中对话框中完成;触屏的格式栏是一行，可横向滚动。提交后可以在发件箱查看排队状态。失败原因显示在窗口通知里。
    侧边栏与列表的宽度由用户拖动,存在本机 NSH storage 的 `fluxmail.columns`(JSON,不可用的值回到默认),重开按上次宽度。
  - **邮件搜索与列表布局**：往来邮件的「查看全部」进入邮件搜索页，显示联系人地址与收发方向筛选，不用对话框。桌面邮箱可在左右阅读与单行列表间切换；列表按列对齐联系人、主题和时间，点击邮件或搜索结果在工作台标签中阅读，关闭后可回到原列表。
    - 动效清单：切换布局时原位替换内容，不拉伸正文；搜索与阅读沿用工作台标签的选中、关闭反馈，手机沿用页面返回。布局按钮、筛选与邮件行沿用共享控件的悬停、焦点和按压洗色；虚拟行回收、筛选和翻页不做逐行入场，加载与重试留在结果区。减少动态效果沿用共享控件策略。
  - **联系人标签**:按保存状态、账户与分组找人，列表选择后在详情核对地址、编辑、写信或查看往来。手机从列表进入名片再返回，读信与写信从当前地址打开人物卡，保留真实地址。表单草稿属于编辑器，列表按联系人 ID 维护选择，保存由通讯录事件刷新；方向键浏览、回车选择，弹层关闭归还焦点。
    - 动效清单：侧栏、列表选择与行按压沿用 sidebar/list 的洗色；换人仅更新详情，不移动列表；滚动回收与搜索结果不做逐行入场。收藏切换使用按钮选中态。地址选择、排序菜单和人物卡随触发点展开，编辑、分组与选择器沿用 modal 进退场；窄屏沿用系统栈返回，减少动态效果时遵循共享控件的降级策略。载入、失败与无匹配在当前栏反馈。
  - **设置标签**:左侧分区栏(`Accounts` / `General`(仅桌面)/ `Appearance`,`Sidebar` 样式的 Tabs),右侧阅读栏:分区名(大标题)+ 分区内容。
  - **状态栏**:起始端账户数(按下打开账户设置),末端主题菜单(跟随系统 / 浅 / 深,图标随当前模式)。
  - **命令面板**:标题栏的搜索按钮或 `⌘K` / `Ctrl+K` 打开;列出 `commands::Command` 中当前可用的命令,按组(Go to / Accounts / Settings / Theme / View)。
    新增命令 = `Command` 加一个变体(标题、分组、可选快捷键、执行),面板与快捷键自动获得它。快捷键:`⌘,` 设置、`⌘W` 关闭标签(没有可关闭的标签时关闭窗口，见 7.6)、`⇧⌘W` 关闭窗口、`⌘K` 面板;Windows / Linux 用 `Ctrl`。
  - 桌面邮件列表与阅读栏共用实色 `card` 底层，侧栏是其上的浮动面板;侧栏开合时始终保留这层纸面。
- **手机 / 平板**(Ready):无账户时是欢迎整窗;有账户时 `ui::columns`(紧凑时一次一栏:选邮箱进入列表(`DoubleColumn`),返回回到侧边栏;
  iOS 的 `UISplitViewController` 自己处理),侧边栏底部 `Settings`。设置是叠在侧边栏(或欢迎页)上的页面,顶部分段标签,系统返回关闭。
- **欢迎**:应用字形、`Welcome to FluxMail` 与一句说明,下方卡片里是添加方式(`Google`、`Other email`,各自打开对话框的表单),
  再下方 Ghost `Settings` 打开外观分区(先选语言 / 外观再加账户)。
- **添加账户对话框**(所有平台):第一步选方式(`Google` / `Other email`),第二步是该方式的表单(说明、Email address、可选 Display name、
  `Back` 与提交:`Add` 或 `Sign in with Google`)。欢迎页的选项直接打开第二步;账户设置、侧边栏 `+`、命令面板打开第一步。
  添加成功后对话框关闭；地址和显示名校验留在表单，运行错误进入通知，输入保留。
- **账户分区**：桌面左列选择邮箱，底部固定添加入口。右列用方向键切换邮箱信息和签名，跟随当前账户。手机保留单列和全屏编辑。
  邮箱信息显示服务、同步状态和同步间隔。OAuth 账户可从这里或异常通知重新授权，密码账户从服务器设置修改密码。移除前确认。
  签名页按发件身份预览签名，编辑时保留账户上下文，分组填写发件信息、签名和回复位置，底部固定取消与保存。
- **运行错误**：同一账户连续遇到同一种同步错误只通知一次，恢复或移除账户后撤回对应通知。编辑身份期间暂缓显示同步通知，保存失败仍立即提示。其余错误保留到手动关闭。
  Gmail 请求受限时显示等待建议；没有缓存邮件的邮箱区分同步中、同步暂停、加载失败和确实为空。无法打开账户时，整窗错误保留重试入口。
- **窗口位置**:主窗口 `restore_bounds(true)`,NSH 按窗口 id 记住大小、位置与模式(最大化 / 全屏),
  下次在当前显示器上按它打开(显示器不在时由 NSH 放到现有显示器上)。

文案(英文,句首大写):空态 `No accounts yet` / `Add an email account to get started.`;
地址错误 `Enter an email address.`、`An email address has exactly one @.` 等;重复 `That address is already added.`;
显示名过长由引擎拒绝,原因转成句子显示。账户数 `No accounts` / `1 account` / `%{count} accounts`(翻译表没有复数规则,分三个键)。

键盘与无障碍:

- 工作台的键盘顺序依次为可用的侧栏开关、标签条、搜索、活动栏、当前标签内容和状态栏。
  标签条与活动栏用方向键移动并显示;侧边栏邮箱、设置分区同样是一组 tab。
- 对话框:打开时焦点进入,Escape / 按遮罩 / `Close` 关闭;命令面板的输入框持有焦点,方向键移动高亮,Return 执行,输入为空时 Escape 关闭。
- 菜单:触发器 Space / Return 打开,方向键移动,Escape 关闭;触发器名称说明对象(`Actions for <address>`、`Theme`)。
- 在任一输入框按 Return 提交;按钮 Enter / Space 触发(`nsh_base` 的 Button)。
- 键盘焦点环用 `focus_visible`;禁用与忙碌(提交中)由 `disabled` / `busy` 暴露,不只靠颜色。
- 名称:输入框用标签;`Add`;每行删除按钮名为 `Remove <address>`;标签的关闭按钮名为 `Close <标签>`;仅图标的控件(返回、活动栏位置、
  添加账户、对话框关闭)都有名称,活动栏位置另有提示;错误句 `role=Alert`;分区、侧边栏分组与对话框标题 `role=header`。
- 删除先确认(AlertDialog):标题 `Remove <address>?`,正文只说后果,动作 `Cancel` / `Remove`。
- 提交期间按钮禁用并标记 `busy`,防止重复提交;任何编辑清除上一次的错误。

### 动效清单(先写,后实现)

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 按钮、标签、活动栏位置悬停、按下 | 颜色过渡(`transition`)`FAST_MS`、`SOFT_SETTLE`;按下缩放 `PRESS_SCALE`(仅图标的 `PRESS_SCALE_ICON`) | 无过渡、无缩放,颜色直接切换 |
| 输入框聚焦 | 边框色与焦点环过渡 `INSTANT_MS` | 保持过渡(只是颜色),不位移 |
| 提交中(busy) | 禁用样式不透明度过渡 `FAST_MS`;文字不变 | 无过渡 |
| 标签 / 字形变化 | 主题菜单触发器的图标随模式原地替换;按钮文字恒定 | — |
| 选中项移动 | 标签条、活动栏、侧边栏邮箱、设置分区:一块选中底色由 `nsh_base` Tabs 原生弹簧滑到当前项 | 直接到位 |
| 主窗口表面切换(状态 → 工作台 / 欢迎 → 邮件) | 新表面交叉淡入 `BASE_MS`(`ui::cross_fade`);只在表面种类变化时触发,不随账户增减 | 直接出现 |
| 桌面工作台标签切换、设置分区切换 | 内容首帧即显示，选中指示器滑向当前项 | 指示器直接到位 |
| 标签打开 / 关闭 | 打开的标签淡入 `FAST_MS`;关闭立即卸载,选中底滑到新的当前标签 | 直接出现 |
| 切换邮箱 | 同一来源有缓存时立即画出列表，后台更新保留可读行，侧栏选中底色滑向当前邮箱 | 选中底色直接到位 |
| 邮件列表回顶 | 首行离开视口后，右下角显示上箭头，沿用工具栏按压反馈。点击后原生滚动到顶部，首行可见时收起按钮，保留阅读和勾选状态 | 直接定位到顶部 |
| 下拉刷新邮件 | 列表顶部继续下拉，原生指示器跟随手势，达到阈值后松开同步当前范围。后台同步不主动拉开列表 | 保留原生手势反馈，页头图标不旋转 |
| 会话与多选 | 正文下方按新到旧列出同一会话的其他邮件，共用阅读栏滚动条。接近末尾就地追加摘要，保留阅读位置，失败时在原处重试。打开历史邮件保留列表顺序和位置，仅高亮列表中已有的对应行。会话行和勾选沿用邮件行 `settle`，批量操作就地切换，按钮使用 `FAST_MS` 按压反馈 | 直接切换 |
| 桌面列表选择 | Ctrl/Cmd 单击增减单封，Shift 单击从锚点连续选择。鼠标拖动时半透明主题色选框紧跟指针，命中行实时高亮，松开才显示批量操作和复选框，避免拖动中行宽变化 | 选框同步跟随，行色直接切换 |
| 批量操作 | 选中邮件后显示读状态、星标、移动、删除和更多。读状态和星标复用阅读栏的图标切换和按压反馈；混选时反向操作放在更多菜单。数量和“全选 / 取消全选”原地更新 | 图标直接切换，不缩放 |
| 桌面账户与标签 | 右键账户名和更多按钮共用账户菜单动效；Cmd/Alt 加 1–9 按从左到右的位置激活标签，沿用单击反馈 | 菜单和标签直接切换 |
| 首次归档 | 没有默认目标时，单封和同账户多选复用文件夹搜索面板的开合与键盘导航。选中已有文件夹或明确新建后记住该账户的选择并归档，取消不移动。可在文件夹管理中更换或恢复默认。已归档或无移动权限时隐藏入口 | 直接显隐 |
| Gmail 归档与分类 | 在“全部邮件”旁直接显示虚拟归档。分类组默认收起，沿用账户的展开箭头、侧栏选中态和键盘操作。切换视图清空旧选择，列表按当前账户已同步的邮件筛选 | 直接显隐 |
| 文件夹、身份签名、规则与自动回复 | 管理入口复用菜单与对话框动效，保存时禁用对应操作，确认与错误就地显示 | 直接显隐 |
| 定时发送、加密、模板 | 选项沿用菜单和对话框入场，选择结果就地更新，发送沿用忙碌反馈 | 直接切换 |
| 退订与会议回复 | 跟随正文显示，按钮沿用 `FAST_MS` 反馈，确认弹窗关闭后在原处更新结果 | 直接切换 |
| 邮件行悬停、按下、选中 | 行底色过渡(`settle`,`FAST_MS`、`SOFT_SETTLE`):悬停洗色、按下加深、选中转为 `selection` 底;行不缩放 | 颜色直接切换 |
| 未读圆点(读状态切换) | 圆点常驻其槽，透明度与缩放过渡到 0 / 1(`settle`),文字不移动 | 直接显隐 |
| 邮箱消息到达、星标变化 | 虚拟行按消息 ID 原地更新，保留列表位置；分隔线随选中行隐藏 | 同左 |
| 侧栏未读数变化 | 数字原地替换(数据刷新，不加动效) | — |
| 同步中 | 同步按钮图标持续旋转(`animate_spin`),同步结束停止;副标题显示“正在同步” | 不旋转，仅忙碌状态 |
| 阅读栏打开另一封邮件 | 新信从顶部原位淡入 `FAST_MS`，工具栏与快速回复保持固定。正文初次排版前不露出下方历史列表；旗标变化不重播入场 | 直接出现 |
| 本地正文 | 有安全 HTML 时直接显示，不用纯文本过渡。正文请求和 HTML 首屏合计等待超过 150ms 时显示加载动画，收到正文高度或加载完成通知即撤下 | 静态加载提示 |
| 工具栏按钮悬停、按下 | 洗色 `INSTANT_MS`;按下缩放 `PRESS_SCALE_ICON`,`SOFT_SETTLE` | 无缩放，颜色直接切换 |
| 星标、读状态切换 | 新图标从 0.6 缩放并淡入(`BASE_MS`、`SOFT_SETTLE`),星标填充为 `star` 色 | 图标直接替换 |
| 阅读栏移动、删除、垃圾邮件与原文 | 沿用工具栏洗色和按压 `PRESS_SCALE_ICON`（`FAST_MS`、`SOFT_SETTLE`），原文和移动复用对话框入场；加载、重试与复制反馈原位切换，关闭回到阅读栏 | 不缩放，对话框直接出现 |
| 邮件移动与误标恢复 | 最近一次操作在窗口底部提示 8 秒，沿用通知的 `RISE_SM` / `FAST_MS` 入场，悬停暂停，移开继续。撤销、查看、关闭沿用按钮洗色与按压；查看和统一垃圾邮件入口沿用邮箱选中和阅读栏转场。永久删除只二次确认，不提供撤销。 | 直接显示和切换，计时不变 |
| 找回邮件 | 统一垃圾邮件入口沿用侧栏键盘选中反馈。查看时滚到已加载的目标；跨页则在目标文件夹顶部临时显示该邮件。单列表布局沿用阅读标签切换，返回列表保留定位。 | 直接选中和定位 |
| 阅读栏链接与发件人历史 | 悬停时在正文底部浮显单行目标站点，移出即隐藏，不挤动正文。会话之后单列同账户同发件人的其他邮件，沿用会话行 `settle` 和滚动分页。服务器查找按钮显示忙碌状态，结束后原位反馈 | 提示和结果直接切换 |
| 附件卡片悬停、按下与预览/确认弹窗 | 卡片洗色与按压缩放 `PRESS_SCALE`(`FAST_MS`、`SOFT_SETTLE`)，下载图标按压缩放 `PRESS_SCALE_ICON`;预览框与链接确认框复用对话框入场(`BASE_MS` 遮罩 + `SLOW_MS` 面板上浮缩放) | 无缩放，弹窗直接出现 |
| 搜索框聚焦、清除按钮出现 | 焦点环过渡 `INSTANT_MS`;清除按钮淡入 `INSTANT_MS` | 直接出现 |
| 正文、服务器发现、同步与提交 | 等待时显示进度或忙碌状态，结果或恢复入口就地更新；运行错误进入窗口通知，字段校验在表单内上浮淡入 | 无脉冲或位移 |
| 阅读与写信 | 紧凑窗口使用平台分栏转场，写信与服务器配置复用窗口对话框的入场和焦点处理 | 分栏由平台处理，对话框直接出现 |
| 桌面邮箱侧栏收起 / 展开 | 标题栏开关触发原生布局动画，`BASE_MS`、`SOFT_SETTLE`。侧栏展开至上次拖动的宽度 | 直接到目标宽度 |
| 紧凑窗口进出列表栏 | 分栏 / 导航栈的平台转场 | 由平台处理 |
| 对话框 / 命令面板开合 | 遮罩淡入 `BASE_MS`;面板透明度 + 上浮 `RISE_MD` + 从 `ENTER_SCALE` 长大,`SLOW_MS`、`SOFT_SETTLE`;关闭立即卸载(任务已完成) | 直接出现 |
| 动态入口的“隐藏/显示快速回复”命令 | 复用命令面板动效;关闭面板后只切换阅读器底部输入区,保留草稿与正文滚动容器,恢复时沿用输入框 `FAST_MS` 焦点过渡 | 直接切换 |
| 添加账户换步 | 新步骤从末端(前进)或起始端(返回)滑入 `SLIDE_LG` 并淡入,`BASE_MS`;标题原地替换 | 直接出现 |
| 菜单开合、提示出现 | 从触发器一侧滑出 `RISE_SM` + 从 `ENTER_SCALE` 长大 + 淡入,菜单 `FAST_MS`、提示 `INSTANT_MS`;离开时反向 | 菜单无过渡;提示直接出现 |
| 账户列表出现 | 已有账户与分区内容同时显示，新账户随事件插入 | 同左 |
| 切换账户、邮箱信息与签名 | 侧栏行沿用 `settle`，标签选区随焦点滑动，详情按账户切换，编辑器沿用对话框入场 | 选区直接到位 |
| 重新授权与同步恢复 | 按钮沿用按压反馈，等待浏览器期间禁用，状态文字原地更新。授权失败沿用通知入场，恢复后对应提示立即消失 | 状态直接替换 |
| 签名样式、格式与预览 | 选项沿用分段控件动效，预览随输入原位更新，避免每次按键打断阅读 | 直接替换 |
| 列表行离开 | 无动效:`each` 在事件到达时立即卸载该行,列表立刻收拢。删除已由确认框把关,立即反馈比延迟更清楚 | — |
| 空态 ↔ 列表 | 收到引擎事件后直接替换 | 同左 |
| 行内错误 / 错误态出现 | `Motion::entering`:透明度 + 上浮 `RISE_SM`,`FAST_MS`;同一条错误文字内容变化时原地替换(提交时错误先清空再出现,所以每次都重新入场) | 直接到位 |
| 运行错误通知出现 / 关闭 | 从底边上浮 `RISE_SM` 并淡入，`FAST_MS`、`SOFT_SETTLE`。手动关闭立即移除，下一条入场。切换窗口与对话框时同一条通知保留，不重复播报。 | 直接出现或关闭 |
| 删除确认框 | 平台 AlertDialog,系统自带动效,应用不加 | 由系统处理 |
| 列表增减引起的布局变化 | 无 `LayoutAnimation`:事件来自引擎,到达时刻与用户操作不同步,无法保证动画只作用于这一次更新 | — |
| 拖动 / 滑动 | 桌面分隔线保持发丝线宽。进入拖拽区时，中央短圆角握柄在 `FAST_MS` 内淡入，拖动时加深，移出时淡出。列宽直接跟随指针，重开时恢复。iOS 侧边栏滑入由系统处理。 | 握柄即时显隐 |
| 加载 | 上浮 `RISE_SM` 淡入(`FAST_MS`);柔底圆盘内 `Icon::Loader` 按 `SPINNER_MS`(850ms) 律动旋转,外圈 `PULSE_RING_MS`(1600ms) 柔和扩散呼吸,状态到达即替换 | 静止圆环,不旋转不扩散 |
| 持续 / 实时 | 无 | — |

## 6. 窗口外壳:标题栏、主题、语言、玻璃

**标题栏**(仅桌面):窗口 `TitleBarStyle::Hidden`,高 `TITLE_BAR_HEIGHT`(40pt)。系统仍画窗口按钮(macOS 红绿灯在左,
Windows 11 标题按钮与 GTK 窗口控件按桌面设置的位置),`nsh_base::title_bar` 让内容避开它们,其余区域拖动窗口。
工作台的标题栏放标签条与搜索,全屏时保留(标签在其中);状态与手机 / 平板的欢迎用 `titlebar()`:标题 `app.name`,macOS 居中,
其余平台靠起始边,`muted_foreground`、`text_sm` 中粗,全屏时系统不留标题栏区域则不渲染。标题栏底色是外壳 / 所在表面的底色,开玻璃时材质同样透过它。
邮箱侧栏开关在系统窗口控件之后，与系统控件预留区、标签组各隔 8pt。按钮热区 28 × 28pt。有账户且邮件标签打开时可用，其他标签保留同宽拖动空间，标签位置稳定。

**偏好**(`store::Preferences`):主题模式(跟随系统 / 浅 / 深)、强调色(Neutral / Blue / Violet / Emerald)、
语言(跟随系统 / English / 简体中文)、玻璃(开关、背景不透明度 40–100%、模糊模式和自定义强度 0–100%，步进均为 1%)。
存在本机 NSH storage 的 `fluxmail.preferences`(JSON,缺字段取默认,不透明度读入时夹到范围内),不进邮件引擎。
`ui::appearance::apply` 用 effect 把它们应用到界面:`set_color_scheme`、`i18n::set_locale`、`set_tokens`。

**语言**:所有面向用户的文字是 `locales/en.json` / `locales/zh.json` 的键,两份文件键集合相同(单测保证)。
`zh` 是所有 `zh-*` 系统语言的回退;缺键回退英文。组件只运行一次,文字一律以 `tr(key)` 闭包传入,切换语言时原地更新;
存储层错误是结构化的 `store::Message`,显示时才翻译。引擎给出的细节(英文)原样嵌入 `%{detail}`。

**玻璃**:

| 平台 | 透明窗口 | 材质 |
|---|---|---|
| macOS | 是 | 默认跟随系统，macOS 26 起使用 Liquid Glass，旧版使用随窗口激活状态变化的侧栏材质；自定义使用窗口后方模糊 |
| Windows 11 | 是 | 无 / Mica / Acrylic / 自定义窗口后方模糊 |
| Linux、iOS、Android、Web | 否,窗口不透明 | 无;外观标签只显示一行说明 |

自定义强度决定原生模糊层与清晰桌面的混合比例，0% 仍可透视；背景不透明度只改变上方底色，不淡化文字。
macOS 打开“降低透明度”时临时使用不透明窗口，关闭后恢复原设置。
卡片、对话框、菜单等浮起表面保持不透明。桌面主窗口里不用 `nav_stack` / `nav_page`:NSH 在 macOS / Windows 给每个导航页垫一层窗口色的不透明底,
会把玻璃整块盖住(`ui::pane::window_page` 只在非桌面建导航栈;工作台、对话框与命令面板都不建导航页)。
模糊“无”仍透明,只是不加材质。
关玻璃时窗口不透明、`Backdrop::None`,不透明度与模糊控件禁用(仍可见,说明它们依赖开关)。

## 7. 设置的外观分区

桌面从设置标签、手机 / 平板从设置页打开;欢迎页的 `Settings` 直接打开这一分区。
四个分区:主题、强调色(每项带自身主题的 `primary` 色块)、语言(各语言名用其自身文字书写)、窗口(玻璃)。
每次改动立即生效并保存,没有“保存”按钮。

键盘与无障碍:每组单选一个 Tab 停靠点,方向键移动并选中;开关 Space 切换;滑杆方向键步进。
单选组名 = 分区标题,开关名 = 标签(说明是 hint),滑杆名 = 标签,值以百分比显示。

### 动效清单

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 单选项选中移动 | 选中项底色、阴影过渡 `FAST_MS` + `SOFT_SETTLE`(`motion::settle`) | 直接切换 |
| 开关切换 | 轨道颜色与拇指位移 `translate_x` 过渡 `FAST_MS` + `SOFT_SETTLE` | 直接到位 |
| 滑杆拖动 | 无过渡:拇指跟手 | — |
| 主题 / 强调色 / 语言切换 | 无:令牌与文字整体替换,一次提交完成 | — |
| 玻璃开关、模糊模式、系统降低透明度 | 窗口材质由系统切换；系统提示原位显隐 | 由系统处理 |
| 背景不透明度、模糊强度 | 百分比与底色或材质混合比例跟手，无过渡 | — |
| 禁用(玻璃关、系统限制或非自定义模式) | 不透明度到 `DISABLED_OPACITY`,无过渡 | — |
| 分区切换 / 设置打开 | 分区选中底色弹簧滑动。桌面内容立即显示。手机 / 平板打开设置时使用平台转场，切换分区时内容淡入 | 分区内容和选中底色直接到位，系统转场由平台处理 |


### 阅读栏翻译

阅读工具栏在原文按钮后显示翻译图标，仅在检测到其他语言且用户启用快捷按钮时出现。更多阅读操作菜单始终提供手动翻译和按钮显隐选项，显隐偏好与设置中的翻译开关同步并保存在本机。只在用户发起翻译后显示进度和译文操作栏。

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 快捷按钮显隐、悬停和按压 | 位置直接更新，图标沿用阅读工具栏的 `swap_in`、`FAST_MS` 和 `PRESS_SCALE_ICON` | 直接切换 |
| 更多阅读操作菜单、翻译开关 | 沿用菜单开合与设置开关动效 | 直接切换 |
| 翻译进度和结果 | 沿用译文栏的 `rise_in` 和加载图标旋转 | 直接显示，图标静止 |

### 阅读栏与通知中的验证码

发件人信息下方只用一行，左侧拦截提示与右侧验证码等高。查看源内容用蓝色代码图标，仅本次显示用绿色眼睛，始终允许用琥珀色盾牌。可用操作直接显示，沿用阅读工具栏的悬停、按压与加载动效。窄栏先缩短提示，省略验证码标签，保留完整等宽码和复制按钮。复制保留前导零和大小写，不带分隔符。没有识别结果、明确过期或已标为钓鱼邮件时隐藏验证码。

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 验证码随正文到达 | 验证码条 `FAST_MS` 淡入，切信或过期直接移除 | 直接显隐 |
| 悬停和点击复制 | 阅读栏图标按钮沿用 `FAST_MS` 与 `PRESS_SCALE_ICON`，悬停提示用 `INSTANT_MS` 淡入淡出；灵动岛沿用头部图标按钮。剪贴板返回后原位切换为对勾或警示图标，同步更新辅助名称，短暂提示后复原 | 不缩放，提示和反馈直接切换 |

## 7.5 macOS 灵动岛与新邮件通知

仅在 macOS 桌面端生效（非 macOS 平台不在设置中显示通知分区，也不挂载灵动岛浮层窗口）。

- **设置分区（通知）**：单选组选择收到新邮件时的通知方式——**系统通知**（`System`）、**灵动岛通知**（`DynamicIsland`，默认）或**全部都要**（`Both`）；提供系统通知权限状态/授权入口与灵动岛一键预览按钮。
- **灵动岛窗口**：独立 `WindowKind::Overlay` 透明无边框浮层（`WindowLevel::AboveDock`、`Workspaces::All`、`WindowPointerEvents::BoxNone`、`activate: false`、`focusable: true`），锚定在主屏刘海中央（`Display::cutouts`）或屏幕顶部中央，顶部两侧带内凹圆弧耳与刘海融为一体，不抢占前台应用焦点。
- **通知头部**：时间紧随发件人，主题独占第二行。点击头像或文字打开邮件；右侧独立的开信封按钮将当前邮件标为已读并收起，叉号按钮与 Esc 只关闭当前通知。两者均不打开主窗口，预览不修改邮件。紧凑与展开时均可用，支持悬停提示和键盘操作。
- **快速回复**：悬停展开输入框与圆形向上发送按钮 → 提交后经 `Command::SendWithUndo` 进入可撤销进度条（`Sending to …` + `Undo`），此时隐藏头部快捷操作 → 撤销还原草稿，或完成后转为绿色 `✓ Sent!` 胶囊并收回刘海。

- **复制验证码**：紧凑与展开状态下，当前邮件识别出验证码时，在标为已读左侧显示复制按钮。复制不打开主窗口、不标为已读、不关闭通知，也不清空回复草稿。

### 动效清单

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 灵动岛弹出 / 收回刘海 | `AnimatedValue` 弹簧（`stiffness: 320, damping: 28, mass: 0.9`）驱动 `origin_top` 下的 `scale`（0.86 ↔ 1.0）、`translate_y`（-26pt ↔ 0pt）与 `opacity`（0 ↔ 1） | 直接显隐，无缩放与位移 |
| 紧凑 ↔ 展开快速回复 ↔ 发送中 ↔ 已发送 | `ElementRef::animate_layout` 原生弹簧布局过渡（`stiffness: 340, damping: 30`）；底部胶囊淡入 `FAST_MS` | 直接切换尺寸与内容 |
| 发送倒计时进度条 | `AnimatedValue::timing` 线性扫过 `scaleX`（0 → 1，`origin_left`），时长与撤销窗口一致 | 仍线性显示剩余进度 |
| 发送按钮状态与按压 | 空输入态与就绪态底色过渡 `FAST_MS`、`SOFT_SETTLE`；按压缩放 `PRESS_SCALE_ICON` | 颜色直接切换，无缩放 |
| 撤销按钮悬停 / 按下 | 颜色过渡 `INSTANT_MS`；按压缩放 `PRESS_SCALE` | 颜色直接切换，无缩放 |
| 标为已读 / 关闭通知 | 圆形底色随悬停、按下加深，`INSTANT_MS` + `SOFT_SETTLE`，按压缩放 `PRESS_SCALE_ICON`；触发后沿用收回动效 | 颜色直接切换，无缩放，直接收起 |

## 7.6 后台常驻与菜单栏图标

仅桌面(macOS / Windows / Linux)。`store::Residency` 持有主窗口，引擎与通知在窗口隐藏时照常运行。

- **关闭主窗口**:主窗口 `close_on_press: false`,关闭按钮、系统关闭键与菜单关闭项都交给 `Residency::close_main_window`。
  按偏好 `CloseAction`(存在 `fluxmail.preferences` 的 `closeAction`):`Background`(默认)隐藏窗口、应用继续运行;`Quit` 退出。系统注销 / 关机总是退出。
- **快捷键**:`⌘W` / `Ctrl+W` 先关闭可关闭的标签;邮件标签不可关闭时关闭窗口(同上规则)。`⇧⌘W` / `Ctrl+Shift+W` 直接关闭窗口。
- **macOS 后台运行**:关闭到后台时隐藏程序坞图标，只保留菜单栏图标；重新显示主窗口时恢复程序坞图标。最小化不隐藏图标。
- **重新显示**:再次启动(`on_reopen`)、托盘菜单、通知或灵动岛点击都把窗口从最小化恢复、显示并聚焦。
- **应用图标**:信封的折线组成前倾的 M。蓝底上，白色纸面向右上方延伸，折痕处的蓝色阴影沿各自的折面淡出至纸白。单色版只保留折纸轮廓。
- **菜单栏图标**(`set_tray`;Windows 通知区域、Linux StatusNotifierItem):`assets/tray/tray.svg` 是 18pt 单色模板图，放大 M 下方的留白，按面板文字色着色(macOS 跟随菜单栏深浅)。
  收件箱有未读时换 `tray-unread.svg`:右上翼尖留出弧形缺口，让未读圆点与主体分开。
  菜单:未读时首行 `N unread in Inbox`(不可点)+ 分隔线;`Open FluxMail`、`New Message`(有可发信账户才可用)、`Check for New Mail`(有账户才可用)、分隔线、`Quit FluxMail`。
  所有桌面平台均左键单击显示并聚焦主窗口，右键单击打开菜单。提示文字为应用名，有未读时带数量。语言切换后菜单随之更新。
- **设置分区(通用)**:单选 `关闭主窗口时`(保持后台运行 / 退出 FluxMail)+ 说明;开关 `登录时打开`(系统登录项，打开设置时读取当前状态，修改后重新读取;
  `nsh run` / `cargo run` 下不可用，macOS 等待登录项批准时给出说明)。

### 动效清单

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| 窗口隐藏 / 重新显示 | 无应用动效：窗口显隐由系统处理 | 由系统处理 |
| 菜单栏图标切换未读状态 | 无：图标原地替换 | — |
| 关闭行为单选、登录时打开开关 | 复用第 7 节的单选与开关过渡 | 同第 7 节 |
| 登录项说明出现 | 原地出现 | 同左 |

## 8. 测试

- `src/store/message.rs`:错误句子与每条 `Message` 在两种语言都有文字的单元测试。
- `src/i18n.rs`、`src/ui/theme.rs`、`src/store/preferences.rs`、`src/store/columns.rs`:语言文件键一致与语言选择;每个强调色能解析且只改强调色;
  偏好读写、缺字段与越界值;不可用的分栏宽度回到默认。
- `src/nav.rs`、`src/commands.rs`:邮箱、分区、命令与分组的文字都有翻译;快捷键不重复;命令按分组连续排列。
- `tests/accounts.rs`(`nsh_testing::Headless`,Android 手机,每个测试用自己的 `tempfile` 数据目录,真实引擎 + 真实 SQLite):
  首启欢迎页给出两种添加方式;对话框返回到选择、关闭;Return 添加首个账户进入邮件且对话框关闭;非法地址报错且不添加、编辑后错误消失;
  Google 方式先校验地址;空地址;显示名过长;账户分区:列出账户、从对话框添加后关闭、无名账户按地址列出且不重复;重复地址(含大小写)保留输入;
  删除先确认、只有 Remove 才删、删掉最后一个后回到欢迎页;重启后进入邮件;存储打不开时显示失败态、修复后 Try again 恢复;
  显示错误时切换语言,对话框与欢迎页文字随之翻译。iOS 的分栏是系统控件,Headless 不布局,不在此覆盖。
- `tests/mail.rs`(Headless):桌面加首个账户后邮件标签从欢迎换成三栏,收件箱选中,账户出现在侧边栏与状态栏;工作台与设置标签都不建导航页;
  侧边栏按下与 Tab 顺序 + 方向键切换邮箱;`⌘,` 以标签打开设置、切分区、回到邮件、关闭标签;`⌘W` / `Ctrl+W` 关闭当前标签并显示前一个、邮件不可关闭时隐藏窗口;
  命令面板过滤并执行命令后关闭、不可用的命令不列出、Escape 关闭;侧边栏 `Add account` 经对话框添加第二个账户;
  拖动两个分栏手柄后重启,分栏按拖动后的宽度打开;Android 手机一次一栏且返回回到侧边栏;手机上设置叠在侧边栏上。
- `tests/appearance.rs`(Headless,按 `Os` 切换平台):欢迎页打开外观分区、返回关闭;选中文后全应用翻译且重启后保留;
  主题与强调色重启后保留;macOS 玻璃默认开(侧边栏材质、主窗口最小宽度容得下三栏)、关闭后窗口不透明且相关控件禁用;
  Windows 强模糊用 Acrylic、模糊“无”仍透明;Linux 不提供玻璃且窗口不透明,手机不提供玻璃。
- `tests/background.rs`(Headless):macOS / Windows / Linux 关闭主窗口后窗口隐藏、应用不退出,reopen 后重新显示;通用分区选“退出”后关闭即退出且重启后保留;
  托盘菜单项与可用状态、切换中文后菜单文字随之翻译;手机没有托盘与通用分区。
- `App.test.tsx`:根组件冒烟测试,不依赖持久状态(`nsh test` 的运行器可能没有数据目录)。

Headless 测试只证明行为。**未做 GUI 验证**:light / dark 外观、系统字号放大、触屏尺寸、
减少动效下的实际观感,均未在运行的应用里目测。
