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
src/ui/        令牌、主题分层、标题栏、窗口玻璃与带样式的控件(nsh_base 行为 + theme() 颜色)
src/pages/     窗口与页面:欢迎、邮件分栏、设置(账户 / 外观标签);只用 ui 控件,只经 Store / Preferences 读写
src/i18n.rs    locales/ 编进二进制的翻译表与 tr();src/nav.rs 当前邮箱、紧凑时显示哪几栏、设置是否打开及哪个标签
src/lib.rs     App:打开默认 backend,加载偏好并应用到界面,按 Store 状态切换主窗口内容(状态 / 欢迎 / 邮件),桌面上挂载设置窗口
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
shadcn `cssVars`,目前只设圆角)叠在 NSH 默认主题上;`themes/<palette>.json` 只覆盖强调色相关令牌
(`primary`、`primary-foreground`、`ring`、`sidebar-*`,light / dark 各一份),由 `ui::theme::app_theme` 逐对象合并后
`set_tokens`。新语义色先写进 `theme.json`,再用 `theme().color("name")`。

| 角色 | 令牌 | 用在 |
|---|---|---|
| 页面底 / 文字 | `background` / `foreground` | 内容栏、页头、标题 |
| 侧边栏 | `sidebar`、`sidebar_foreground`、`sidebar_accent`(选中底)、`sidebar_primary`(图标) | 邮件窗口侧边栏 |
| 卡片 | `card` / `border` | 欢迎页的表单卡片、图标底块 |
| 列表行 | `card` / `card_foreground` | 行底与行标题 |
| 次要信息 | `muted_foreground` | 地址行、占位符、说明、“Optional” |
| 主操作 | `primary` / `primary_foreground` | Add 按钮 |
| 悬停洗色 | `accent` | Outline 按钮悬停 / 按下 |
| 破坏性与错误 | `destructive` | Remove 文字与色调、行内错误文字 |
| 边界 | `border`、`input`、`ring` | 列表边框与分隔线、输入框 / 按钮边框、键盘焦点环 |

| 尺寸令牌 | 值 | 说明 |
|---|---|---|
| 圆角 | `theme().radius`(0.625rem) | 按钮、输入框、列表容器、状态面板共用一档 |
| 控件最小高度 | 指针 32pt / 触屏 44pt | `tokens::control_height()`;文字变大时控件随内容变高 |
| 页面内边距 `GUTTER` | 16pt | 页面、页头、栏内容 |
| 内容最大宽度 | 560pt | 宽窗口下的阅读栏(设置) |
| 欢迎栏最大宽度 `WELCOME_MAX_WIDTH` | 400pt | 欢迎页的问候与表单 |
| 占位说明最大宽度 `PLACEHOLDER_MAX_WIDTH` | 280pt | 空栏的说明文字换行宽度 |
| 欢迎图标底块 `HERO_TILE` | 56pt | 欢迎页顶部的应用字形 |
| 主窗口最小尺寸 | 860 × 520pt | 侧边栏 + 邮件列表 + 阅读栏都放得下;默认打开 1200 × 760,之后按上次的大小、位置与模式打开 |
| 分栏初始宽度 `SIDEBAR_WIDTH` / `LIST_WIDTH` | 320pt / 320pt | 桌面侧边栏与邮件列表首次打开的宽度;用户拖动后记住 |
| 设置窗口尺寸 | 640 × 620pt | 首次打开的大小;之后按上次的大小与位置打开 |
| 焦点环宽度 | 2pt | 画在边框外侧,`focus_visible` |
| 分隔线 | 1pt | 列表行之间的发丝线(列表底色透出) |

间距沿用 NSH 的 4pt 步进:标签与控件 `gap_1`(4);标签与 “Optional” `gap_2`(8);行内元素与分区标题到内容 `gap_3`(12);
表单字段组 `gap_4`(16);分区之间 `gap_6`(24)。字号:页标题 `text_lg` + 半粗;分区标题
默认字号 + 半粗;控件、行与说明 `text_sm`;“Optional”`text_xs`。

控件按平台选一档高度(见上),`xs / sm / lg` 尺寸等页面需要时再加,不预先声明。

## 3. 动效令牌

定义在 `src/ui/motion.rs`,控件里不写裸数字。只声明已被使用的令牌。

| 令牌 | 值 | 用在 |
|---|---|---|
| `INSTANT_MS` | 120ms | 输入框边框 / 焦点环的颜色变化 |
| `FAST_MS` | 180ms | 按钮按压与状态、行内错误出现、错误态出现 |
| `BASE_MS` | 240ms | 主窗口内容切换(状态 / 欢迎 / 邮件)、设置标签切换、空栏占位淡入 |
| `SLOW_MS` | 360ms | 列表行出现 |
| `SOFT_SETTLE` | cubic-bezier(0.22, 1, 0.36, 1) | 按压与到位的减速曲线 |
| `RISE_SM` | 4pt | 错误信息上浮 |
| `RISE_MD` | 8pt | 列表行上浮 |
| `PRESS_SCALE` | 0.97 | 按钮按下 |
| 行波 | 每行晚 50ms,最多算 10 行 | 页面打开时的首批行 |

减少动效:`Motion::play / entering` 在系统要求减少动效时直接落到终点;按钮的过渡与按压缩放、
加载文字的脉冲在创建时读取 `reduce_motion()`,开启时不挂载。

## 4. 控件(`src/ui/`)

页面只从 `ui` 取控件,不直接用 `nsh_base` 的控件,不写颜色、圆角或字号。

| 控件 | 说明 |
|---|---|
| `button(Variant, label)` | `Primary`(表单的默认提交)、`Outline`(普通动作)、`Danger`(破坏性:destructive 文字 + 10% / 20% / 40% 色调)、`Ghost`(页头动作:悬停才有底色)。休息 / 悬停 / 按下 / 焦点环 / 禁用(`DISABLED_OPACITY` 0.5)齐全;调用方加 `on_press`、`busy`、`disabled`、`accessibility_label` 与布局 |
| `text_field(label_key, value)` | 可见标签在上,受控输入;`.optional()`、`.placeholder(key)`、`.email()`(邮箱键盘、不自动大写 / 纠正)、`.on_edit()`、`.on_submit()`。输入框的无障碍名称就是标签 |
| `caption(text)` | 一组控件的可见标签(与 `text_field` 的标签同款) |
| `inline_error(message)` | 控件下方的错误句,`role=Alert`,上浮 4pt 淡入 |
| `list(rows)` / `list_row(title, detail, action, delay)` | 一个带边框的表面,行间发丝线;行 = 标题 + 可选详情 + 末尾动作,创建时上浮淡入 |
| `empty_state` / `loading_state` / `error_state` / `note` | 空、加载(`busy`,文字脉冲)、失败(标题 `Alert`、说明、恢复按钮);`note` 说明某功能为何不提供 |
| `confirm_destructive(title, consequence, action)` | 平台 AlertDialog:取消 + 破坏性动作;只有该动作返回 `true` |
| `choice(label_key, options, selected, on_select)` / `option(value, key).swatch(color)` | 分段单选:`radio_group`,一个 Tab 停靠点,方向键移动并选中;选中项为 `background` 底 + 阴影,可带色块。`.disabled()` 整组禁用 |
| `switch_row(label, hint, checked, on_change)` | 整行可按的开关:标签 + 可选说明在前,开关在行尾;无障碍名称只用标签,说明作为 hint |
| `slider_row(label, (min, max, step), value, shown, on_change)` | 标签与当前值在上、滑杆在下;方向键步进,Page Up / Down 大步,Home / End 到两端。`.disabled()` |
| `page(title).back(..).content(..)` / `reading_column(content)` / `section(title, content)` | 叠在导航栈上的页面(手机 / 平板的设置):`nav_page` 外壳(iOS / Android 用系统页头,桌面与 Web 用应用页头,含返回)+ 居中滚动栏;分区标题为 `role=header` |
| `columns(layout, visibility, on_visibility_change, sidebar, list, detail)` | 邮件窗口三栏。桌面是 `nsh_base` 的 `dock_area`:侧边栏为左侧不可折叠停靠区,列表与阅读栏分中间;手柄(`adjustable`,名称 `Column width`)拖动改宽,结束时宽度存入 `store::ColumnLayout`,下次按它打开。其他平台是 `split_view`(iOS 系统分栏,紧凑时一次一栏),每栏一个导航栈 |
| `pane(surface, title).subtitle(..).back(..).footer(..).untitled().over(..).content(..)` | 分栏里的一栏:`Sidebar` 用 `sidebar` 色、`Content` 用 `background` 色,都 × 玻璃不透明度,`Content` 在起始边画发丝线。桌面是普通的列(页头即标题栏:拖动窗口、避开窗口按钮;macOS 侧边栏不显示标题,红绿灯在那里);其他平台是导航栈的一页,`over` 为叠在其上的页面。紧凑窗口(iOS 除外)由应用显示返回按钮 |
| `sidebar_heading(key)` | 侧边栏分组标题:`text_xs` 半粗、`muted_foreground`、`role=header` |
| `tab_list(variant, label, items, selected, on_select)` / `tab_item(value, icon, key)` | `nsh_base` 的 Tabs:一个 Tab 停靠点,方向键移动并选中;一块选中底色原生弹簧滑到当前项(减少动效时直接到位)。`Sidebar`(整行,侧边栏选中色)与 `Segmented`(居中分段) |
| `splash(content, over)` / `hero(icon, title, lead)` / `card(content)` | 没有分栏时的整窗:标题栏 + 居中栏(桌面普通列,其他平台导航栈的一页,`over` 叠在其上);顶部应用字形与问候;带边框阴影的表单卡片 |
| `pane_placeholder(icon, title, hint)` | 空栏:字形、标题、说明居中,淡入 |
| `icon(icon, size)` / `icon_button(icon, name)` / `icon_label_button(variant, icon, text)` | Lucide 线性图标(ISC),`currentColor` 随文字色;图标对屏幕阅读器隐藏,名称在所属控件上 |
| `titlebar()` | 无分栏窗口(欢迎、状态)的自绘标题栏(见第 6 节) |

控件展示页(gallery)等真有需要时再建,避免只为展示而存在的代码。

## 5. 主窗口与设置

主窗口内容随 `Store::load()` 与账户数量切换,只在切换到另一种表面时重建(交叉淡入 `BASE_MS`):

- **状态**(Loading / Failed):整窗居中,`Opening your accounts…`(脉冲,`busy`)或
  `Couldn’t open your accounts` + 具体原因 + `Try again`。
- **欢迎**(Ready,无账户):应用字形、`Welcome to FluxMail` 与一句说明,下方卡片里是添加账户表单(按钮占满卡片宽),
  再下方 Ghost `Settings` 打开外观标签(先选语言 / 外观再加账户)。开玻璃时整窗透出材质。
- **邮件**(Ready,有账户):`ui::columns` 三栏:侧边栏(`Mailboxes` 分组:收件箱、草稿、已发送、归档、废纸篓;
  底部 `Settings`)、邮件列表(标题为当前邮箱,副标题 `All accounts`)、阅读栏。引擎还没有邮件,列表与阅读栏显示
  占位说明。开玻璃时三栏都透出材质:侧边栏与内容栏各用自己的底色 × 同一不透明度。
  桌面上侧边栏与列表的宽度由用户拖动,存在本机 NSH storage 的 `fluxmail.columns`(JSON,不可用的值回到默认),重开按上次宽度。
  紧凑窗口一次一栏:选邮箱进入列表(`DoubleColumn`),返回回到侧边栏;iOS 的 `UISplitViewController` 自己处理。
- **窗口位置**:主窗口与设置窗口都 `restore_bounds(true)`,NSH 按窗口 id 记住大小、位置与模式(最大化 / 全屏),
  下次在当前显示器上按它打开(显示器不在时由 NSH 放到现有显示器上)。
- **设置**:桌面是独立的对话框窗口(`WindowKind::Dialog`,父窗口 `main`,不透明,Escape / 关闭按钮关闭),
  `⌘,` / `Ctrl+,` 打开;手机 / 平板是叠在侧边栏(或欢迎页)上的页面,系统返回关闭。顶部分段标签 `Accounts` / `Appearance`。
  账户标签:`Add account` 表单 + `Your accounts` 列表(或空态);删掉最后一个账户后主窗口回到欢迎页,设置保持打开。

文案(英文,句首大写):空态 `No accounts yet` / `Add an email account to get started.`;
地址错误 `Enter an email address.`、`An email address has exactly one @.` 等;重复 `That address is already added.`;
显示名过长由引擎拒绝,原因转成句子显示。

键盘与无障碍:

- 侧边栏邮箱是一组 tab:一个 Tab 停靠点,方向键移动并选中,Space / Return 按下;名称为邮箱名,列表名 `Mailboxes`。
- 欢迎页 Tab 顺序 = 视觉顺序:Display name → Email address → Add → Settings;账户标签:标签组 → 表单 → 各行 Remove。
- 在任一输入框按 Return 提交;按钮 Enter / Space 触发(`nsh_base` 的 Button)。
- 键盘焦点环用 `focus_visible`;禁用与忙碌(提交中)由 `disabled` / `busy` 暴露,不只靠颜色。
- 名称:输入框用标签;`Add`;每行删除按钮名为 `Remove <address>`;仅图标的返回按钮名为 `Back`;错误句 `role=Alert`;
  分区与侧边栏分组标题 `role=header`。
- 删除先确认(AlertDialog):标题 `Remove <address>?`,正文只说后果,动作 `Cancel` / `Remove`。
- 提交期间 Add 禁用并标记 `busy`,防止重复提交;任何编辑清除上一次的错误。

### 动效清单(先写,后实现)

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| Add / Remove / Try again 悬停、按下 | 颜色过渡(`transition`)`FAST_MS`、`SOFT_SETTLE`;按下缩放 `PRESS_SCALE` | 无过渡、无缩放,颜色直接切换 |
| 输入框聚焦 | 边框色与焦点环过渡 `INSTANT_MS` | 保持过渡(只是颜色),不位移 |
| 提交中(Add busy) | 禁用样式不透明度过渡 `FAST_MS`;文字不变 | 无过渡 |
| 标签 / 字形变化 | 无:按钮文字恒定,忙碌只靠禁用样式与 `busy` 状态 | — |
| 选中项移动 | 侧边栏邮箱、设置标签:一块选中底色由 `nsh_base` Tabs 原生弹簧滑到当前项 | 直接到位 |
| 主窗口表面切换(状态 → 欢迎 → 邮件) | 新表面交叉淡入 `BASE_MS`(`ui::cross_fade`);只在表面种类变化时触发,不随账户增减 | 直接出现 |
| 切换邮箱 | 列表栏的占位说明淡入 `BASE_MS`;栏标题原地替换 | 直接出现 |
| 紧凑窗口进出列表栏 | 分栏 / 导航栈的平台转场 | 由平台处理 |
| 列表行出现 | `Motion::entering`:透明度 0→1 + 上浮 `RISE_MD`,`SLOW_MS`,`SOFT_SETTLE`;页面打开时的首批行按 50ms 错开(最多 10 行),之后新增的行无延迟 | 直接到位 |
| 列表行离开 | 无动效:`each` 在事件到达时立即卸载该行,列表立刻收拢。删除已由确认框把关,立即反馈比延迟更清楚 | — |
| 空态 ↔ 列表 | 无动效:一次性的内容替换,行本身带入场 | — |
| 行内错误 / 错误态出现 | `Motion::entering`:透明度 + 上浮 `RISE_SM`,`FAST_MS`;同一条错误文字内容变化时原地替换(提交时错误先清空再出现,所以每次都重新入场) | 直接到位 |
| 删除确认框 | 平台 AlertDialog,系统自带动效,应用不加 | 由系统处理 |
| 列表增减引起的布局变化 | 无 `LayoutAnimation`:事件来自引擎,到达时刻与用户操作不同步,无法保证动画只作用于这一次更新 | — |
| 拖动 / 滑动 | 桌面分栏宽度:`dock_area` 的手柄 1:1 跟手,无缓动;重开时直接按记住的宽度布局;iOS 侧边栏滑入由系统处理 | 同左 |
| 加载 | 文字脉冲(`animate_pulse`),状态到达即替换 | 不脉冲 |
| 持续 / 实时 | 无 | — |

## 6. 窗口外壳:标题栏、主题、语言、玻璃

**标题栏**(仅桌面):窗口 `TitleBarStyle::Hidden`,高 `TITLE_BAR_HEIGHT`(52pt,macOS 统一工具栏高度)。系统仍画窗口按钮(macOS 红绿灯在左,
Windows 11 标题按钮与 GTK 窗口控件按桌面设置的位置),`nsh_base::title_bar` 让内容避开它们,其余区域拖动窗口。
标题 `app.name`:macOS 居中,其余平台靠起始边;`muted_foreground`、`text_sm` 中粗。全屏时系统不留标题栏区域,
标题栏不渲染。分栏窗口里每栏的页头就是该栏的标题栏(栏标题与动作在其中);无分栏的窗口用 `titlebar()`。标题栏底色就是所在表面的底色,开玻璃时材质同样透过它。

**偏好**(`store::Preferences`):主题模式(跟随系统 / 浅 / 深)、强调色(Neutral / Blue / Violet / Emerald)、
语言(跟随系统 / English / 简体中文)、玻璃(开关、背景不透明度 40–100% 步进 5、模糊 无 / 柔和 / 强)。
存在本机 NSH storage 的 `fluxmail.preferences`(JSON,缺字段取默认,不透明度读入时夹到范围内),不进邮件引擎。
`ui::appearance::apply` 用 effect 把它们应用到界面:`set_color_scheme`、`i18n::set_locale`、`set_tokens`。

**语言**:所有面向用户的文字是 `locales/en.json` / `locales/zh.json` 的键,两份文件键集合相同(单测保证)。
`zh` 是所有 `zh-*` 系统语言的回退;缺键回退英文。组件只运行一次,文字一律以 `tr(key)` 闭包传入,切换语言时原地更新;
存储层错误是结构化的 `store::Message`,显示时才翻译。引擎给出的细节(英文)原样嵌入 `%{detail}`。

**玻璃**:

| 平台 | 透明窗口 | 材质(柔和 / 强) |
|---|---|---|
| macOS | 是 | Liquid Glass(`NSGlassEffectView`,铺在内容下):clear / regular |
| Windows 11 | 是 | DWM:Mica / Acrylic |
| Linux、iOS、Android、Web | 否,窗口不透明 | 无;外观标签只显示一行说明 |

开玻璃时窗口 `transparent`:整窗透出材质,侧边栏背景为 `sidebar` × 不透明度,内容栏与无分栏的整窗为 `background` × 不透明度;
卡片等浮起表面保持不透明。桌面主窗口里不用 `nav_stack` / `nav_page`:NSH 在 macOS / Windows 给每个导航页垫一层窗口色的不透明底,
会把玻璃整块盖住(`ui::pane::window_page` 只在非桌面建导航栈)。
模糊“无”仍透明,只是不加材质。
关玻璃时窗口不透明、`Backdrop::None`,不透明度与模糊控件禁用(仍可见,说明它们依赖开关)。

## 7. 设置的外观标签

桌面从设置窗口、手机 / 平板从设置页打开;欢迎页的 `Settings` 直接打开这一标签。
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
| 玻璃开关、不透明度、模糊 | 无应用动效:窗口属性与材质由系统切换 | 由系统处理 |
| 禁用(玻璃关) | 不透明度到 `DISABLED_OPACITY`,无过渡 | — |
| 标签切换 / 设置打开 | 分段标签的选中底色弹簧滑动;标签内容交叉淡入 `BASE_MS`;桌面设置窗口由系统开合,手机 / 平板用导航栈的平台转场 | 选中底色直接到位,内容直接出现;系统转场由平台处理 |

## 8. 测试

- `src/store/message.rs`:错误句子与每条 `Message` 在两种语言都有文字的单元测试。
- `src/i18n.rs`、`src/ui/theme.rs`、`src/store/preferences.rs`、`src/store/columns.rs`:语言文件键一致与语言选择;每个强调色能解析且只改强调色;
  偏好读写、缺字段与越界值;不可用的分栏宽度回到默认。
- `tests/accounts.rs`(`nsh_testing::Headless`,Android 手机,每个测试用自己的 `tempfile` 数据目录,真实引擎 + 真实 SQLite):
  首启欢迎页与表单;Return 添加首个账户进入邮件窗口;非法地址报错且不添加、编辑后错误消失;空地址;显示名过长;
  设置账户标签:列出账户、添加后表单清空、无名账户按地址列出且不重复;重复地址(含大小写);
  删除先确认、只有 Remove 才删、删掉最后一个后回到欢迎页;重启后进入邮件窗口;存储打不开时显示失败态、修复后 Try again 恢复;
  显示错误时切换语言,错误与欢迎页文字随之翻译。iOS 的分栏是系统控件,Headless 不布局,不在此覆盖。
- `tests/mail.rs`(Headless):桌面加首个账户后欢迎页换成三栏且收件箱选中;侧边栏按下与方向键切换邮箱;
  设置在独立窗口打开、切标签、关窗即关闭;`⌘,` 打开设置;拖动两个分栏手柄后重启,分栏按拖动后的宽度打开;
  Android 手机一次一栏且返回回到侧边栏;手机上设置叠在侧边栏上。
- `tests/appearance.rs`(Headless,按 `Os` 切换平台):欢迎页打开外观标签、返回关闭;选中文后全应用翻译且重启后保留;
  主题与强调色重启后保留;macOS 玻璃默认开(侧边栏材质、主窗口最小宽度容得下三栏)、关闭后窗口不透明且相关控件禁用;
  Windows 强模糊用 Acrylic、模糊“无”仍透明;Linux 不提供玻璃且窗口不透明,手机不提供玻璃。
- `App.test.tsx`:根组件冒烟测试,不依赖持久状态(`nsh test` 的运行器可能没有数据目录)。

Headless 测试只证明行为。**未做 GUI 验证**:light / dark 外观、系统字号放大、触屏尺寸、
减少动效下的实际观感,均未在运行的应用里目测。
