# FluxMail 设计说明

本文记录 App 层(`src/`)的分层、设计令牌、动效令牌、`ui` 控件、窗口外壳(标题栏、主题、语言、玻璃),
以及各页面的动效清单。引擎与协议见 `crates/`;架构总览见 `AGENTS.md`。

## 1. 分层与数据流

```
crates/fluxmail-proto   线协议:Query / Response / Command / Event / Failure(wasm32 可编译)
crates/fluxmail-engine  引擎:Engine::query / execute / subscribe,Storage trait
crates/fluxmail-store-sqlite  SQLite 实现的 Storage

src/backend/   Backend trait(协议级,与传输无关)+ LocalBackend(进程内引擎)
src/store/     Store:唯一的共享状态所有者(signal 私有);Preferences:外观与语言偏好(本机 NSH storage)
src/ui/        令牌、主题分层、标题栏、窗口玻璃与带样式的控件(nsh_base 行为 + theme() 颜色)
src/pages/     页面:只用 ui 控件,只经 Store / Preferences 读写
src/i18n.rs    locales/ 编进二进制的翻译表与 tr();src/nav.rs 叠在账户页上的路由栈
src/lib.rs     App:打开默认 backend,加载偏好并应用到界面,挂载窗口、标题栏与导航栈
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
| 页面底 / 文字 | `background` / `foreground` | 根视图、页头、标题 |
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
| 页面内边距 `GUTTER` | 16pt | 页面与页头 |
| 内容最大宽度 | 560pt | 宽窗口下的阅读栏 |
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
| `page(title).back(..).action(key, ..).content(..)` / `section(title, content)` | `nav_page` 外壳(iOS / Android 用系统页头,桌面与 Web 用应用页头,含返回与一个 Ghost 动作)+ 居中滚动栏;分区标题为 `role=header` |
| `titlebar()` | 桌面自绘标题栏(见第 6 节) |

没有图标族:返回与页头动作用文字按钮。控件展示页(gallery)等真有需要时再建,避免只为展示而存在的代码。

## 5. 账户页

页面主体随 `Store::load()` 切换:

- Loading:`Opening your accounts…`(脉冲文字,`busy`)。
- Failed:`Couldn’t open your accounts` + 具体原因 + `Try again`。
- Ready:`Add account` 分区(表单)与 `Your accounts` 分区(列表或空态)。

文案(英文,句首大写):空态 `No accounts yet` / `Add an email account to get started.`;
地址错误 `Enter an email address.`、`An email address has exactly one @.` 等;重复 `That address is already added.`;
显示名过长由引擎拒绝,原因转成句子显示。

键盘与无障碍:

- Tab 顺序 = 视觉顺序:Display name → Email address → Add → 各行 Remove。
- 在任一输入框按 Return 提交;按钮 Enter / Space 触发(`nsh_base` 的 Button)。
- 键盘焦点环用 `focus_visible`;禁用与忙碌(提交中)由 `disabled` / `busy` 暴露,不只靠颜色。
- 名称:输入框用标签;`Add`;每行删除按钮名为 `Remove <address>`;错误句 `role=Alert`;分区标题 `role=header`。
- 删除先确认(AlertDialog):标题 `Remove <address>?`,正文只说后果,动作 `Cancel` / `Remove`。
- 提交期间 Add 禁用并标记 `busy`,防止重复提交;任何编辑清除上一次的错误。

### 动效清单(先写,后实现)

| 变化 | 工具与令牌 | 减少动效 |
|---|---|---|
| Add / Remove / Try again 悬停、按下 | 颜色过渡(`transition`)`FAST_MS`、`SOFT_SETTLE`;按下缩放 `PRESS_SCALE` | 无过渡、无缩放,颜色直接切换 |
| 输入框聚焦 | 边框色与焦点环过渡 `INSTANT_MS` | 保持过渡(只是颜色),不位移 |
| 提交中(Add busy) | 禁用样式不透明度过渡 `FAST_MS`;文字不变 | 无过渡 |
| 标签 / 字形变化 | 无:按钮文字恒定,忙碌只靠禁用样式与 `busy` 状态 | — |
| 选中项移动 | 无:本页没有选中状态 | — |
| 列表行出现 | `Motion::entering`:透明度 0→1 + 上浮 `RISE_MD`,`SLOW_MS`,`SOFT_SETTLE`;页面打开时的首批行按 50ms 错开(最多 10 行),之后新增的行无延迟 | 直接到位 |
| 列表行离开 | 无动效:`each` 在事件到达时立即卸载该行,列表立刻收拢。删除已由确认框把关,立即反馈比延迟更清楚 | — |
| 空态 ↔ 列表 | 无动效:一次性的内容替换,行本身带入场 | — |
| 行内错误 / 错误态出现 | `Motion::entering`:透明度 + 上浮 `RISE_SM`,`FAST_MS`;同一条错误文字内容变化时原地替换(提交时错误先清空再出现,所以每次都重新入场) | 直接到位 |
| 删除确认框 | 平台 AlertDialog,系统自带动效,应用不加 | 由系统处理 |
| 列表增减引起的布局变化 | 无 `LayoutAnimation`:事件来自引擎,到达时刻与用户操作不同步,无法保证动画只作用于这一次更新 | — |
| 拖动 / 滑动 | 无 | — |
| 加载 | 文字脉冲(`animate_pulse`),状态到达即替换 | 不脉冲 |
| 持续 / 实时 | 无 | — |

## 6. 窗口外壳:标题栏、主题、语言、玻璃

**标题栏**(仅桌面):窗口 `TitleBarStyle::Hidden`,高 `TITLE_BAR_HEIGHT`(40pt)。系统仍画窗口按钮(macOS 红绿灯在左,
Windows 11 标题按钮与 GTK 窗口控件按桌面设置的位置),`nsh_base::title_bar` 让内容避开它们,其余区域拖动窗口。
标题 `app.name`:macOS 居中,其余平台靠起始边;`muted_foreground`、`text_sm` 中粗。全屏时系统不留标题栏区域,
标题栏不渲染。标题栏底色就是窗口底色,开玻璃时材质同样透过它。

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
| macOS | 是 | `NSVisualEffectView`:窗口背景 / 弹出框 |
| Windows 11 | 是 | DWM:Mica / Acrylic |
| Linux、iOS、Android、Web | 否,窗口不透明 | 无;外观页只显示一行说明 |

开玻璃时窗口 `transparent`,根视图背景为 `background` × 不透明度;模糊“无”仍透明,只是不加材质。
关玻璃时窗口不透明、`Backdrop::None`,不透明度与模糊控件禁用(仍可见,说明它们依赖开关)。

## 7. 外观页

从账户页页头的 `Appearance` 动作打开(`nav` 路由栈),返回关闭;iOS / Android 的系统返回由 `on_dismiss` 同步路由。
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
| 页面进出 | 导航栈的平台转场 | 由平台处理 |

## 8. 测试

- `src/store/message.rs`:错误句子与每条 `Message` 在两种语言都有文字的单元测试。
- `src/i18n.rs`、`src/ui/theme.rs`、`src/store/preferences.rs`:语言文件键一致与语言选择;每个强调色能解析且只改强调色;
  偏好读写、缺字段与越界值。
- `tests/accounts.rs`(`nsh_testing::Headless`,每个测试用自己的 `tempfile` 数据目录,真实引擎 + 真实 SQLite):
  空态与表单;有效账户入列并清空表单;无名账户按地址列出且不重复显示;Return 提交;
  非法地址报错且不入列、编辑后错误消失;空地址;显示名过长;重复地址(含大小写);
  删除先确认、只有 Remove 才删;重启后账户仍在;存储打不开时显示失败态、修复后 Try again 恢复;
  显示错误时切换语言,错误与页面文字随之翻译。
- `tests/appearance.rs`(Headless,按 `Os` 切换平台):页头打开外观页、返回关闭;选中文后全应用翻译且重启后保留;
  主题与强调色重启后保留;macOS 玻璃默认开、关闭后窗口不透明且相关控件禁用;Windows 强模糊用 Acrylic、
  模糊“无”仍透明;Linux 不提供玻璃且窗口不透明,手机不提供玻璃。
- `App.test.tsx`:根组件冒烟测试,不依赖持久状态(`nsh test` 的运行器可能没有数据目录)。

Headless 测试只证明行为。**未做 GUI 验证**:light / dark 外观、系统字号放大、触屏尺寸、
减少动效下的实际观感,均未在运行的应用里目测。
