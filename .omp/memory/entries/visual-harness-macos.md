---
id: visual-harness-macos
kind: fact
summary: 目视检查用 nsh test <x>.test.tsx --target macos:app.screenshot(path) 在真实 AppKit 出 PNG(headless 不出图，不准启动 GUI 时用 layout_nodes + view_style 导出 SVG 看布局与配色),app.layout(selector) 量尺寸;默认后台窗口不抢焦点,--foreground 才成为活动应用;种子数据靠 TSX 入口把 sqlite 写进 process.dataDir 再挂 <App ephemeral />;open 的 width/height 在 macOS 不生效(窗口先开 480×360),open 后须立刻 setViewport;本机真实点击会以 PressOutside 随机关掉已打开的菜单;PDF 预览的截图约 3 秒后会假空白，改用 screencapture
anchors: []
verified: 2026-12-26
ttl_days: 120
---

## 结论
- `nsh test file.test.tsx --target macos` 在真实 macOS 宿主上跑 TSX 测试:`await app.screenshot("/abs/out.png")` 得到窗口内容 PNG(2x);headless 运行不画图。`open(entry, { platform, width, height, colorScheme, storage })` 设初始外观与偏好,之后 `app.setViewport(w, h)` 改窗口尺寸。
- 窗口默认开在后台(不抢键盘),测试输入直接送给它;`--foreground` 让它成为活动应用。`--filter <name>` 只跑一个测试。应用内 `log::warn!` 会出现在测试输出里,可作探针。
- `app.layout(selector)` 返回 `{x, y, width, height, hidden, clipped}`,`app.value(selector)` 读输入框文本,`app.shows(selector)` 判断是否在屏;`app.keyboard.press("escape")` 走应用快捷键 → 菜单 → 聚焦输入框 → 返回的顺序。
- `app.press()` 之后指针停在控件上,约 500ms 后该控件的 tooltip 会出现在截图里;要干净截图先 `app.hover` 到别处。
- `open(entry, { width, height })` 在 `--target macos` 下不决定窗口大小:窗口先以 480×360 打开,`setViewport` 才把它拉到目标尺寸。若等内容出现后再 `setViewport`,列表行已按窄栏排过字,约 1/8 的会话里个别行的文字停在窄宽度的栅格上(核心 `app.layout` 报的宽度正确,画面里是 "A / … / My de…"),直到该行重新绑定。这是 NSH 调整窗口时暂缓文字重排的竞态,不是应用缺陷:应用窗口最小 900×560,列表栏宽不随窗口变。
- 菜单 / 弹出层在桌面是独立窗口:测试窗口开着菜单时,这台机器上任何真实的鼠标按下(用户或别的自动化在点别的应用)都会让它以 `OpenChangeReason::PressOutside` 关闭,`--foreground` 也一样。表现为"打开菜单 → 稍后按菜单项"随机报 `no pressable view matches`,或浮层里的输入框丢键。这不是应用缺陷。
- 选择器在这里会漏:看得见的输入框可能报 `no input matches`,列表里看得见的行可能报 `has no native view`,看得见的按钮 `shows` 可能返回 false(2026-12-23 附件中心三种都遇到,原因未查明)。先看截图再判断是否应用缺陷:输入框改为快捷键聚焦后逐键 `app.keyboard.press`,行改用相邻可命中控件加 `press(selector, { position: { x, y } })` 按坐标点。自 0.11.0 起 `app.onPick` 在所有 `--target` 上都能代答 `Picker`,但本应用用的是 `file_dialog()`,它的打开/保存面板在真机目标上仍无法代答,要截保存进度须在一次性检出里固定目标文件夹。
- `app.screenshot` 对 WebView 里的 PDF 会骗人:PDF 自带的浮动工具条淡出后(约 3 秒)截图变成空白,真实窗口里文档还在。看 PDF 预览改用 `screencapture -x -o -l<窗口号>`(窗口号由一段 Swift 调 `CGWindowListCopyWindowInfo` 得到);`press` 会等界面静止,要拍加载过程须在按下之前就开始连拍。
- NSH 0.11.0 在 macOS 点程序坞图标重新打开时,会把自己的空宿主窗口也显示出来(0.10.1 不会)。`src/store/residency.rs` 的 `hide_empty_host` 把它藏回去:宿主窗口与 `NSApplication` 共用同一个 delegate,应用声明的窗口各有自己的。上游修复后删掉这段。Headless 的 `reopen()` 只发事件,测不到。

## 如何应用
- `open` 之后不等待、立刻 `await app.setViewport(w, h)`,再 `waitFor` 内容(12 个会话 0 次复现);之后才截图。
- 菜单内的步骤要紧跟在打开之后(不夹截图与长等待),失败就重跑;怀疑菜单自己关闭时,临时在 `ui::menu::anchored` 加 `.on_open_change(|e: &nsh_base::MenuEvent| ..)` 打印 `reason` 再下结论。
- 种子数据:写一个一次性 `examples/seed_*.rs` 用 `SqliteStorage` 建库(账户需 `set_account_settings` 才算已配置),TSX 入口用 `fs/promises` 把它复制到 `${process.dataDir}/fluxmail.sqlite`,就绪后再渲染 `<App ephemeral />`(`fluxmail/native`)。
- 偏好走 `storage: { "fluxmail.preferences": JSON.stringify({ themeMode, glass: { enabled, opacity, blur } }) }`。
- 用真实界面复现时:用 Python `sqlite3` 备份本机库(`~/Library/Application Support/cn.fluxmail.app/fluxmail.sqlite`,CLI 无 fts5),删到 8MB 内(`fs.writeFile` 上限 8388608 字节;删多余 `message_bodies` 并 `delete from message_search` 再 VACUUM)。TSX 读写须临时在 `nsh.json` 加 `fs.read` 源目录与 `fs.write: ["${dataDir}"]`,用完改回。`<App ephemeral />` 无凭据，不会联网同步。界面是中文时选择器用中文文字。
- 这些文件是一次性的,检查完删除,不入库。

## 不启动 GUI 时(未经用户要求不得启动)
- 临时写一个 Headless 测试:遍历 `app.screen().layout_nodes()`(`bounds`、`clips`、`text`),样式取 `view_style("view:<id>")`(底色、四边边框、圆角、`effective_opacity`),写成 SVG 后 `resvg a.svg a.png` 再看图。裁剪沿父节点累积,浮层从窗口重新开始;深色要自己垫近黑底;动画先 `run_for(600ms)`。
- 局限:文字宽度按拉丁字符估算(中文按钮像是溢出、长词从中间断开都不是缺陷),图标、阴影、玻璃与原生控件不在画面里;交付时仍注明未做 GUI 验证。
- 2026-12-25 重做日历时用它发现了行为测试没报出的问题:900pt 窗口工具栏被挤出、窄列标题只剩一个字母、色条透出格线。

## 证据
- `.nsh/types/nsh/test.d.ts`(`App`、`Keyboard`、`OpenOptions`);`nsh test --help`(`--target`、`--foreground`、`--display`)。
- 2026-12-10 UI 打磨:用此法截了 light / dark / 玻璃共约 60 张图,并定位了标签条不收缩与通知抢 Escape 两个 headless 测不出的问题。
- 2026-12-10 行文字塌缩:先等 300ms 再 `setViewport` 的 8 个深色玻璃会话里 1 个复现(另有 2 次见于巡检截图);不调 `setViewport` 的截图是 960×720 像素;立刻 `setViewport` 的 12 个会话 0 次。
- 2026-12-10 菜单自行关闭:被动轮询 16 次(阅读器与侧边栏账户菜单、前后台各 8 次)有 14 次在 0.2–8s 内消失,探针打印全部是 `open=false reason=PressOutside`,而测试脚本没有发出任何按下。
