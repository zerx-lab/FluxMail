---
id: headless-selectors
kind: gotcha
summary: Headless 测试:TSX 用 ephemeral;手机分栏设 Os::Android;手机导航页标题自 0.11.0 起算屏上文字;滑杆与活动栏用 Tab 聚焦,外观页模糊强度滑杆须是最后一个 Tab 停靠点;非负 nth;文字 shows、选择器 matches;点击前先等控件出现(满载时会抢跑);窗口合并 OpenWindow 与 SetAttributes;主窗隐藏后用宿主事件;逐个 press_key;假后端不得 panic
anchors: [tests/appearance.rs, tests/mail.rs, tests/mail_engine.rs, tests/compose_advanced.rs, src/ui/switch.rs, src/ui/workbench.rs, src/pages/appearance.rs, src/store/notification_tests.rs]
verified: 2026-12-25
ttl_days: 90
---

## 结论
- NSH 0.9.0 活动栏的 Tab 直接放在 Tabs 下，包进 ContextMenu trigger 会拆散方向键导航。Headless 的 `press` 点设置只切页面，不给标签键盘焦点；用 Tab 进入组后再按方向键、Home。
- `nsh_base::slider` 的角色是 `AccessibilityRole::Adjustable`,选择器写 `role:adjustable[名称]`,`role:slider` 匹配不到。
- NSH 0.9.0 桌面 Headless 的 `press` 滑杆拇指不会赋予键盘焦点(`headless/mod.rs` 的 `press_payload`)，先用 Tab / Shift+Tab 聚焦再发 Home、End、方向键，否则数值不变。
- `nav_page` 的页头动作在 Headless 里同时出现在应用页头与系统页头,`role:button[X]` 匹配 2 个,写 `>> nth=0`。NSH 0.11.0 起,iOS / Android 环境下 `nav_page().title(..)` 的标题是屏上文字,`wait_for`、`shows`、`count` 都能匹配到;断言某段文字不在屏上时要避开与页标题同名的文字。标题可能先于正文出现,要操作页面内容仍等正文独有的文字,如设置账户页的 `Your accounts`。
- iOS / Android 环境下 Tab 只在输入框之间移动,到不了可聚焦的 view(`nsh-testing-0.11.0/src/headless/keyboard.rs:619`)。要测触屏分支上的方向键,用 `Os::Web` 加 `Idiom::Pad`。
- Headless 把中文字符按拉丁字符的宽度排版,测不出中文折行;窄列里的中文标签要按真实字体量宽。
- `>> nth=-1` 不能表示最后一项，解析会报 `not an index: invalid digit found in string`；从 0 开始显式计数，或限定可见父节点。
- 同名单选(主题与语言都有 "System")用组限定:`role:radiogroup[Language] >> role:radio[System]`。
- `switch` 的无障碍名称默认拼接所有子文字(标签 + 说明),要按标签选中须显式 `accessibility_label`。
- 窗口初始属性在 `DesktopCommand::OpenWindow(open).options.attributes`,之后的变化才是 `SetAttributes`;读窗口状态要按顺序合并两者,且只合并 `commands()` 里节点与该窗口 `OpenWindow` 相同的 `SetAttributes`(设置窗口也会发)。
- 切换语言:`set_environment` 里设 `env.locale` 与 `env.locale_settings.languages`(`Languages::parse` 公开但 doc(hidden))。
- `Screen::shows(text)` 只认整段文字,传 `role:..`/`text:..` 选择器或文字开头恒为 false,`assert!(!app.shows(选择器))` 因此永远通过;选择器用 `matches(sel)?` 或 `count(sel)?`。被导航页盖住(不在屏上)的视图不计入 `count`,也按不到。
- 一个测试里连续弹出多个对话框时不要反复换 `on_dialog`:应答在之后的步骤里才求值，会拿新的闭包去答旧的对话框。改用 `answer_dialogs_myself()`,等 `dialogs().len()` 增加后再 `answer_dialog(..)`,见 `tests/calendar.rs` 的 `drag_answering`。
- NSH 0.9.0 Headless 隐藏主窗后,`press("id:dynamic-island-header")` 也匹配不到浮窗按钮(`on screen: []`)。测后台唤回时在 fixture 用 `on_host_event` 绑定同一个动作,用 `send_host_event` 触发,断言 `window_state("main")`。这不验证原生点击。
- `nsh_base::command` 的行是 `role:option[标题]`，列表末尾的扩展命令可能尚未挂载，不能靠 `waitFor` 让它出现。先在 `text:Type a command` 输入查询，再点命令。
- 异步保存后 `wait_for("text:刚填的名字")` 也会匹配尚未关闭的输入框，接着 `press` 找不到可按的行。等列表行独有的无障碍标签，如 `tests/compose_advanced.rs` 中模板名与主题的组合。
- NSH 0.10.1 的 `run_for` 只推进虚拟时钟，不等真实线程；`on_dialog` 只在步骤结束时应答，`wait_for` 期间弹出的对话框不应答。等真实 IO 之后才出现的对话框，要交替 `wait_for_within(目标, 50ms)`(耗实时)与 `run_for`(应答)，见 `tests/mail_engine.rs` 的 `declining_one_bulk_confirmation_saves_only_unflagged_files`。
- NSH 0.10.1 的 `on_focus_in`/`on_focus_out` 每次提交只比对一次焦点。`press_keys(&[..])` 连发时键与键之间可能没有提交，依赖焦点归属的行为会偶发失败(负载下约 2–7%)；这类步骤逐个 `press_key`。
- 默认环境是 iOS 手机，`split_view` 在 iOS 是系统 `UISplitViewController`,Headless 不布局，按侧边栏按钮报 "is covered"。涉及邮件窗口的手机测试设 `config.environment.os = Os::Android`;iOS 分栏只能模拟器或真机看。
- 外观设置页“窗口”分区必须排最后:`tests/appearance.rs` 从页尾 `shift+tab` 一次聚焦模糊强度滑杆，新增设置行插在它前面。
- 正文解析、文件夹操作等异步结果可晚于已显示的文字；`press` 或反向断言前先 `wait_for` 目标控件，否则满载时偶发 `no pressable view matches`。
- `cargo test` 同进程跑全部测试(nextest 每个测试一个进程)。假后端对未写的查询 panic 会被 NSH 接住，却会被 `reader_tests` 的全局 panic hook 算到自己头上；未写的查询返回 `Failure`。
- `nsh test` 的 TSX headless 没有持久数据目录,直接挂 `<App />` 会进入账户打开失败页;要走工作台交互用 `<App ephemeral />`。邮件列表摘要可先于阅读器匹配正文,点击翻译前等按钮本身。
- 自开窗口的 fixture 必须给能力声明(`crate::configure_root(root)`):没有 `windows.overlay` 授权时窗口被拒,内容却仍以普通对话框显示并忽略窗口属性(Escape 会关掉它)。断言前确认 `app.window_state(id)` 是 `Some`。
- 桌面通知一次只显示一条,没有凭据的种子账户启动就会报“Couldn’t sync mail”;等别的后台错误前先关掉它。系统时钟下 `wait_until` 只在有渲染时重查,屏外计数用 `app.wait` 轮询。

## 证据
`tests/appearance.rs` 的 `OPACITY` 和 `window_attributes`，以及 `tests/mail.rs` 的分栏手柄和返回按钮选择器。NSH 0.9.0 的 `slider.rs` 仍使用 `AccessibilityRole::Adjustable`。
