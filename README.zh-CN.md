<div align="center">

<img src="assets/icon/square.png" width="112" alt="FluxMail 图标">

# FluxMail

**全平台原生邮件客户端：一个 Rust 引擎，一套协议，外壳中没有 Web 视图。**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-dea584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
![NSH 0.11](https://img.shields.io/badge/NSH-0.11-3b5bdb?style=flat-square)
[![Platforms](https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux%20%C2%B7%20Android%20%C2%B7%20iOS-native-1f2937?style=flat-square)](#平台)
![Status](https://img.shields.io/badge/status-early%20development-f59f00?style=flat-square)

[English](README.md) · 简体中文

[功能](#功能) · [快速开始](#快速开始) · [架构](#架构) · [配置](#配置) · [MCP 服务](#mcp-服务) · [扩展界面](#扩展界面) · [开发](#开发)

<br>

<img src="assets/providers/gmail.svg" height="26" alt="Gmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/outlook.svg" height="26" alt="Outlook">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/icloud.svg" height="26" alt="iCloud">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/yahoo.svg" height="26" alt="Yahoo">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/fastmail.svg" height="26" alt="Fastmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/proton.svg" height="26" alt="Proton">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/qq.svg" height="26" alt="QQ 邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/netease.svg" height="26" alt="网易邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/foxmail.svg" height="26" alt="Foxmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/aliyun.svg" height="26" alt="阿里邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sina.svg" height="26" alt="新浪邮箱">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sohu.svg" height="26" alt="搜狐邮箱">

<sub>内置服务商预设，其余邮箱通过 autoconfig、DNS SRV/MX 与 Autodiscover 自动发现。</sub>

</div>

<br>

## 功能

<table>
<tr>
<td width="50%" valign="top">

### 支持所有邮件协议
IMAP、POP3、JMAP、Gmail REST 与 Microsoft Graph,经 SMTP 或原生接口发信。服务器支持时实时推送，所有协议均增量同步。

</td>
<td width="50%" valign="top">

### 一次登录
输入地址即可自动发现服务器。Google、Microsoft、Yahoo 支持 OAuth,Microsoft 还支持设备码登录。凭据保存在系统钥匙串中；开启配置同步后，Gmail 和 Outlook 的登录授权由 FluxMail 服务器加密保管，供你的其他设备使用。

</td>
</tr>
<tr>
<td valign="top">

### 默认保护隐私
屏蔽脚本与跟踪像素，远程图片按需加载。校验 DKIM、SPF、DMARC、ARC 与 BIMI。一键退订仅在签名验证通过后提供。官方构建可能每天发送一次匿名使用统计(随机编号、系统、架构、版本),可在设置中关闭。登录 FluxMail 账号后可自选同步邮箱配置：不含密码与邮件，云端加密保存，管理员可以查看。

</td>
<td valign="top">

### 端到端加密
OpenPGP(PGP/MIME、Autocrypt、WKS)与 S/MIME,支持 LDAP 证书查询，全部纯 Rust 实现。

</td>
</tr>
<tr>
<td valign="top">

### 发信可控
撤销发送、定时发送(服务器支持时由服务器暂存)、模板、签名与多身份。通过 Sieve 或服务商 API 管理服务器端规则与自动回复。

</td>
<td valign="top">

### 收件箱井然有序
会话视图、全文搜索、保存的搜索，以及会向你学习的本地垃圾邮件过滤。可置顶、暂放或静音邮件，筛选新发件人，按分类、发件人或域名分组，并决定谁的来信可以提醒你。
附件中心可按文件名、联系人和主题查找附件。已建立索引的附件离线也能查找；信息不全时可刷新重试，或点“获取附件信息”下载尚未下载的邮件，一次补全附件列表。“检查更早的邮件”会查找仍只在服务器上的邮件，附件加入同一个列表，只记录名称和大小；可随时停止，下次继续时不重复检查，预览、打开或保存时才获取那封邮件；POP3 账户不支持。展开同一封邮件中的其他文件，连续预览、回到原信，或在桌面批量保存。桌面端按住鼠标拖过文件即可拖选，按住 Ctrl 或 Cmd 拖动可追加选择。需要确认的附件较多或较大时，会分批询问。

可用筛选面板，也可组合输入 `合同 type:pdf size:>10MB from:张三 to:李四 after:2026-01-01 is:local`。最近使用显示本机最近用过的 50 个附件。清除记录不会删除邮件或文件。

**每月找同一家供应商的发票**，可输入 `发票 from:供应商 type:pdf`，选「近 30 天」，再用书签按钮打开「常用筛选」并命名保存。写信时从附件中心选择同一来源，也能直接应用，日期随当天滚动。当前账户与「全部账户」分别最多保存 20 组，关键词和地址只存在本机。保存筛选不会保存勾选或下载附件。

收到的附件、附件中心里的文件和写信时尚未发出的附件都能预览：PDF、OFD，Office(含旧版 `.doc`、`.xls`、`.ppt`)、OpenDocument、RTF，图片(含 TIFF、Photoshop)，音频、视频，邮件(`.eml`、`.msg`)、日历、联系人，文本与代码，以及 ZIP、7z、RAR、TAR 压缩包。旧版 Office、演示文稿和 RTF 只显示文字，不还原版式。

写信时从回形针菜单进入附件中心，可以复用历史附件。也可在附件中心勾选文件，用所选附件新建空白邮件，不带入原信的收件人、主题和正文，不会自动发送。跨账户添加时请核对来源和发件身份。邮件大小以发件服务器的限制为准，包含编码开销；限制未知时，大邮件会先提示再由你决定是否继续。

已缓存的文件可能被自动清理。选择「保留在本地」可避免自动清理，取消保留后文件重新由缓存管理。中途停止不再下载其余文件。保留的文件仍属于原信，删除或替换原信、移除账户，或邮件服务器重建文件夹，都可能移除文件。如需独立备份，请另存。

</td>
</tr>
<tr>
<td valign="top">

### 通讯录随处同步
CardDAV、JMAP Contacts、Google People 与 Outlook 联系人，双向同步。

</td>
<td valign="top">

### 数据随身带走
将所选邮件、文件夹或账户导出为 mbox 或 Maildir，可按日期、发件人、状态和附件筛选，并包含仅在服务器上的邮件；也可导入 mbox、eml 或 Maildir。备份包含设置、规则与联系人；私钥只在你选择时加入，并用口令保护。绝不包含密码或令牌。

</td>
</tr>
</table>

发件人的 HTML 保持原样：不在邮件上套主题，宽版式自动缩放适配。支持浅色、深色与跟随系统主题及强调色调色板，macOS 与 Windows 11 原生窗口玻璃效果，手机上的磨砂菜单与通知，英文与简体中文界面，所有操作均可通过键盘完成。

## 日常邮件处理

邮件列表的搜索框旁有「高级搜索」和「邮件整理」。也可以在邮件列表中按 `⌘K` 或 `Ctrl+K`，输入「高级搜索」「待办」「订阅」「空间」或「票据」直接进入。整理时默认沿用列表的账户范围，批量操作只作用于当前页勾选的项目。

| 场景 | 操作 |
|---|---|
| 搜不到以前的邮件 | 在「设置」的「账户」中打开「本机邮件与同步范围」，核对该账户最近成功同步的时间、已下载的原件和已索引的正文。对仍有历史邮件的文件夹，每次可加载最多 50 封更早的邮件。 |
| 多个邮箱有一阵子没收到信 | 同步出问题时列表上方会有一行提示：只有一个邮箱时点「重试」或「账户」，多个邮箱时点「查看账户」逐个处理。被限流的邮箱会显示原因或下次重试时间。 |
| 出发前准备离线阅读 | 在高级搜索里将「本机原件」设为「尚未下载」。勾选后选「离线阅读…」，或从文件夹菜单每批检查 50 封缺原件的已同步邮件。核对流量后可停止、继续或重试，未读状态保持不变。「节省流量」会跳过大小未知或超过 10 MB 的邮件。若整批都被跳过，选「检查下一批小邮件」，连上 Wi-Fi 后可选「检查所有大小的邮件」。 |
| 找一份只记得客户和月份的合同 | 在高级搜索中组合收发件人、日期、正文、文件名、类型和标签。记得哪天归档时，可改用「存入文件夹的日期」。若服务器未提供该时间，则按接收时间或邮件日期筛选。本机副本数、正文索引进度和未同步的早期邮件会帮助判断检索范围。 |
| 查一封可能尚未同步的旧邮件 | 在高级搜索里选单个账户，核对显示的邮箱地址，主动打开「也搜索此邮箱服务器」，然后执行搜索。这次的关键词和条件会发给该服务器，可能下载匹配的邮件头。日常输入和新建的智能文件夹仍只查本机。POP3、标签、本机原件状态、附件名和附件类型只能在本机筛选。 |
| 搜索服务器时断网 | 仍可翻看本机结果。超时后，应用会取消排队的查询，停止搜索后续文件夹。服务器可能已收到先前发出的关键词和条件。恢复连接后选「重试」，从第一页重新查找。若切换了邮箱或服务器，请在高级搜索里重新核对账户。 |
| 每周查看近期未读邮件 | 选择「最近 7 天」和「未读」，填入名称后保存为智能文件夹。每次打开都从当时往前推算，也可选择最近 24 小时、最近 30 天或超过 90 天。 |
| 等供应商回信 | 从原信设置待办、备注和提醒。在「待办」按截止日期筛选，可批量顺延或指定日期，也能撤销。本地改期保留服务器待办日期和回复提醒。桌面导出 CSV 或手机复制前会重新核对已选邮件和备注。重开时会补发仍有效的到期提醒，同一封信同一时刻的待办和回复提醒合并为一条。 |
| 减少营销邮件 | 在「订阅」按未读、一键退订或需查看原信筛选。返回时保留筛选、页码和勾选。确认后只提交验证通过的一键退订，网页和邮件退订需逐项处理。请求受理后，批量操作按邮箱、发件人和列表跳过已请求项，即使原信已清理。收到新一期时可从「请求后有新邮件」打开核对。移除账户会清除这些本机记录。 |
| 释放空间 | 在「空间」选账户，用「组合筛选…」查找超过 90 天、至少 10 MB 的带附件订阅邮件。仅列出符合条件的已读邮件。星标、待办、离线保留等保护跨同一服务器邮件的标签生效。核对大小和主题后可移至废纸篓并撤销。清理附件缓存需单独确认，范围是所选账户的所有文件夹，选「全部账户」才会清理所有账户。原件和离线保留的附件不受影响。 |
| 月末报销 | 「票据」按主题和已索引的文件名推荐，也可从原信登记。同一账户其他标签下已登记或忽略的邮件不会重复推荐。按邮件月份筛选，查看分币种合计并批量更新状态。恢复已忽略的票据时，会核对同批和其他月份的重复票号。桌面可导出所选行的 CSV，手机可确认后复制。 |
| 转发前排除重复文件 | 在附件中心勾选多个文件，选「整理所选附件」里的「比较文件内容」。仅比较本机可读取的内容。每组选择一份后，其余相同文件取消勾选，原件及未能比较的项目不变。 |
| 从一批附件里找合同编号 | 勾选后打开「整理所选附件」→「在所选附件中查找…」，核对片段后选「只勾选匹配项」。只查本机预览文本，不下载或识别图片文字。预览可能不全，未能检查的文件会单列。每批最多 128 个文件，每个最多 8 MB，整批最多读取 128 MB，含邮件原件。 |
| 每天重复处理项目邮件 | 在邮件菜单的「快捷操作」里组合已读、星标、置顶、标签和归档、稍后处理或移到指定文件夹。手动执行后可撤销。目标账户或路径变化时，请重新选择目标。 |
| 给一组客户发通知 | 写信时可把公开收件人移到密送并撤销。发送前核对附件、地址和发件账户。服务器代管的邮件要等服务器确认撤回后才能取回编辑。等待超时请先检查发件箱，避免重复发送。 |
| 用旧别名继续跟进 | 如果无法确认「已发送」里的原发件人，请打开邮件，重新选择发件地址并填写收件人。更换发件或草稿服务器时，先核对新主机和受影响的发件箱条目。若确认期间队列发生变化，请重新核对。 |
| 整理重复名片 | 从通讯录的「重复邮箱」查看同一个通讯录里共用邮箱的名片，核对后再决定保留哪几张。导入 vCard 遇到同一标识的不同内容时默认保留本地编辑。 |
| 从邮件安排会议 | 从原信创建本地活动，或在某次会议里选「以此新建」。新活动独立保存，不会自动发送邀请。「查找空档」检查已显示的日历，可调时长、时段和周末。可核对原时区、按年搜索、把提醒推迟到会议结束前。手机支持日程与日视图。 |
| 只请假一次例会 | 在日历打开对应场次，选「仅本次」或「整个系列」。若无法确定场次，请从原始邀请核对范围。原信和日历都显示待发或失败的回复。确认尚未投递时可取消或改答，发送服务器接受后才会更新出席状态。发送结果未确认时，先核对发件箱再决定是否重试。 |
| 迁移日历 | 导入不超过 8 MiB 的 `.ics` 文件前先核对新增、重复与跳过的数量。已有 UID 保留原内容。桌面可导出活动、系列或整个本地日历。 |

**在其他设备归档或移动邮件后**，如果本机还有同一账户下、服务器标识相同的邮件副本，FluxMail 会把原标签下的待办、票据和提醒转到保留的副本；没有这样的副本时先保存下来，等邮件同步到后按 Message-ID、发件人和时间关联回去，服务器重命名或重建文件夹后也一样。没有 Message-ID 的邮件无法这样关联。不同标签各有一份记录时，打开待办或票据即可逐项核对，选择「采用此版本」后再保存。当前编辑的内容会保留为其他版本。只有当前版本触发待办提醒、计入票据合计。已过期的提醒不会因切换版本重新触发。

自动清理规则会跨标签跳过稍后处理、等待回复、关联待办、票据、活动或保留离线附件的邮件。手动永久删除原信或移除账户会删除关联的待办和票据。设置备份不包含这些本机记录、邮件原件或本地日历。换机前请分别保存所需的记录、邮件、附件和日历文件。

**跨账户整理邮件时**，如果同一封信的任一标签下有本机记录、置顶、标签或提醒，改用「复制到…」以保留原信。传输期间新增关联记录时，应用也会保留原信。等目标服务器确认副本后，再在副本上添加待办、票据或活动。

**误删本地活动时**，可在 8 秒内撤销整项删除。恢复的活动保留原标识和已触发的提醒，再次导入同一文件时仍会跳过它。如果期间已导入同一标识的新版，撤销不会覆盖新版。

### 组织办公

| 要做的事 | 操作与核对要点 |
| --- | --- |
| 给部门发通知 | 在通讯录选「导入员工名录…」，从 CSV 或含表头的表格导入。预览后保存到本机。按单位和部门选人，建立本机分组。人员变动后用「与部门名单核对…」逐项确认增减。需要分别发信时，在「邮件合并…」里从部门或本机分组选择，逐人核对。 |
| 发出审批或审阅请求 | 在写信页选「模板… → 常用办公模板」，选择审批申请、文档审阅、通知确认或会议纪要。先预览再填入，已有正文要确认后才会被替换。收件人、附件和已有主题保留。模板生成可编辑的邮件，不会发起线上审批。 |
| 追踪哪些人还需跟进 | 打开已发邮件，选「逐人核对回复…」。关联来信中可能有自动回复，请打开核实。用「单独跟进」起草提醒，或选「建立审阅清单…」，手动选择收件人，按需显示抄送人。本人和密送人不会列出。保存待办才会为每人记一项，收到回复不会自动完成。 |
| 把会议纪要变成待办 | 同一邮箱勾选最多 500 封邮件，选「整理为项目待办…」。打开一封的待办，选「管理行动项… → 批量添加…」。每行填一项，可从表格粘贴“行动内容、负责人”两列，用 `[x]` 标出已完成项。每封最多 50 项，共用截止时间和提醒。填写负责人不会通知对方。 |
| 找出一个人还要做的事 | 在「待办」选「有未完成行动项 → 项目、跟进人和行动项负责人」，选择邮箱并填写或选择完整的负责人标签。项目、整封待办的跟进人和搜索词可以组合保存。例如小林负责跟进采购，小周负责验货，分别填入小林和小周。验货完成后，即使别人还有事没做，该项也不再匹配。要找没人认领的工作，选「有待分配行动项」。 |
| 查找或分派多封纪要里的行动项 | 在单封邮件的「管理行动项」中，可按标题、负责人和状态查找。只改命中的条目，其他内容仍会保存。要跨邮件分派，在「待办」选择有未完成或有待分配行动项的筛选，勾选同一邮箱当前页的邮件，点「处理行动项…」。例如两周的例会都有「核对预算」，可输入「核对预算 采购」按项目缩小范围。同主题邮件会列出发件人和邮件时间，可加上显示的日期来区分。截止日期优先用本机待办日期，其次用回复提醒或邮件待办旗标。全选只勾当前匹配项，切换关键词保留已勾选的行动。点「核对更改」，为所选行动填入负责人，或只标记这些行动完成。所有原记录核对通过才会一起写入。保留整封待办的状态和提醒，不会发送通知。可以撤销最近一次更改，期间另有编辑的记录会跳过。 |
| 只把本人的清单发给同事 | 在上述具体负责人或未分配筛选中勾选邮件，点「交接」直接看这一组。其他待办视图可用「交接 → 按负责人跟进」。同名标签会合并，请核对是否同一人。筛选忽略英文字母大小写，交接时拼写大小写不同的标签需分开选。清单只列本组未完成事项和截止日期，来源主题和草稿 CSV 附件分别勾选。换人后重新勾选，草稿收件人留空。待办列表的普通 CSV 会导出完整记录，包含备注和其他负责人的行动项。 |
| 交接项目或整理周报 | 在「待办」保存常用项目视图。选中待办做「交接」，或用「项目周报」查看本周、上周。周报按本地周一到周日统计邮件日期或截止日期落在该周的待办，每封计一次，显示当前状态。交接与周报的收件人留空，私人备注和行动项明细需分别选择才会带入。 |
| 安排跨团队会议 | 在日历用「当日安排」一起查看会议、到期和逾期待办。用「邮件约时间」选 2–5 个空档，只检查本机可见日历。确定后可在写信页「添加会议…」，或从日历「新建邀请」。收到邀请可选「建议新时间」起草邮件，仍需单独回复邀请。 |
| 提交报销材料 | 在「票据」选择本次要提交的记录，打开「报销清单」，按币种核对总额和票号。起草后可用「从本次票据选原件…」单独挑选凭证，检查附件并填写收件人。 |

**发信前**，可在账户设置中开启「外部收件人提醒」。每个邮箱单独设置，默认关闭。子域名需逐个填写，检查覆盖收件人、抄送和密送。切换共享邮箱后，重新核对发件身份和原有附件。合并发送中途失败时，只重试确定未入队的行。对状态不明的行先检查发件箱和已发送邮件。

项目、行动项和审阅记录都保存在本机。把它们复制到剪贴板、导出或写入邮件前，请核对可分享的范围。草稿可能按账户设置同步到邮件服务器。

**使用 JMAP 共享邮箱时**，在账户的「高级 → 打开的邮箱」里核对当前邮箱。「服务器默认」在首次连接时确定。即使管理员更换了默认邮箱，FluxMail 仍会从原邮箱收发邮件。如果原邮箱已不可用，请手动选定新邮箱并核对切换提示。

切换后，原邮箱的邀请日历和延期提醒会先隐藏，切回并确认原邮箱后再恢复。等原始邀请重新同步后，日历会重新关联能够核实的邮件。系列会议和单次改期的原信分别核对。

### 换机前核对备份

1. 在导出预览里核对文件夹、邮件数和缺失的原件。离线时可选「仅导出本机原件」，联网后再补齐。部分 mbox 导出或有实质漏项的设置备份遇到同名文件时会另存，完成后核对实际文件名和漏项。
2. 导入多个文件后只重试失败项。Maildir 子目录名称无法解析时先修正目录名，或单独导入那个目录。还原设置时，如果某条规则找不到目标文件夹，整组规则会跳过。自动回复也需核对指定的发件身份和副本文件夹。
3. 确认新设备上的邮件和附件可打开，再移除旧账户。特别检查 POP3 收件箱、本机文件夹、未发邮件、未同步的名片和邀请日历。移除本机账户不会取消服务器代管的发信。

### 在新设备上继续跟进和报销

1. 在旧设备的「设置 → 数据 → 迁移本机邮件记录」选择账户。电脑可选「导出账户记录…」，手机可选「复制账户记录…」。每次最多 10,000 封邮件，合计 8 MiB。导出只包含当前打开的邮箱中已关联的记录。使用多个委派邮箱时，请分别切换、同步原信后再导出。JSON 未加密，含邮箱地址、邮箱与邮件标识、日期、文件夹、项目、行动项、负责人、私人备注和票据信息。请妥善保管。CSV 只供查阅。
2. 手机会在确认后将当前这份记录写入剪贴板，其他应用也可能读取。每份最多 240 KiB，同一邮件在多个文件夹中的记录放在一起。请在可信设备粘贴并核对一份后，再选「下一份」。单组过大时改用电脑导出。
3. 在新设备添加同一邮箱，先同步原信和回复，再选「导入记录…」或「粘贴记录…」。核对账户、新增数量和跳过原因后确认。待办、票据、暂放、稍后处理和等待回复提醒分别补缺，已有内容保留。已到期的稍后处理和提醒不会重启。原信不在「已发送」或已有回复时，跳过等待回复提醒。
4. 应用按账户、Message-ID、发件人和日期匹配，多份副本还需核对原文件夹。草稿、垃圾邮件、废纸篓和无法唯一匹配的邮件会跳过。若原信尚未同步，可加载历史邮件后再次导入。单条记录已导入「所有邮件」后，即使后来才同步收件箱标签，重复导入也会保留已登记的内容。原文件按不同文件夹各存一条时，仍分别匹配。

同一个 JMAP 登录名下有多个邮箱时，请分别打开对应的邮箱导出和导入。两台设备即使都选了「服务器默认」，实际打开的邮箱也可能不同。请先同步并核对邮箱名。如果旧文件没有 JMAP 邮箱标识，请在原设备打开对应邮箱后重新导出。切换期间，应用会在本机暂存原邮箱的待办、票据和一键退订记录，暂停提醒。导出预览会提示此账户还有多少条记录在等待原信，其中也包括其他委派邮箱的暂存记录。文件和剪贴板都不会包含这些记录。请分别切回对应邮箱，等原信同步后再导出。移除整个账户也会删除暂存的记录。

## 平台

| 平台 | 后端 | 状态 |
|---|---|---|
| macOS | AppKit | ✓ |
| Windows | Win32 | ✓ |
| Linux | GTK 4 | ✓ |
| Android | 原生 Android UI | ✓ |
| iOS | UIKit | ✓ |
| Web | 经 WebSocket 连接远程引擎 | 计划中 |

## 快速开始

**环境要求:** Rust(edition 2024)、与 `nsh-*` crate 同版本(0.11.0)的 `nsh` CLI,以及 [`cargo-nextest`](https://nexte.st)。Linux 上需安装 GTK 4 与 WebKitGTK 6.0 的开发库(Debian 和 Ubuntu 上为 `libgtk-4-dev` 与 `libwebkitgtk-6.0-dev`);应用运行时同样需要 WebKitGTK 6.0。

```sh
git clone https://github.com/zerx-lab/FluxMail.git
cd FluxMail

cargo run          # 直接从 Rust 根启动原生桌面窗口
nsh run            # 经 NSH 运行同一应用;可加 --target ios | android | macos | linux | windows
```

为当前系统构建安装包，需要 [Task](https://taskfile.dev) 与 [Bun](https://bun.sh):

```sh
task package                  # 发布配置，完整优化，产物在 .nsh/out
task package -- --fast        # 关闭 fat LTO，编译快得多，供本地试用
```

| 系统 | 安装包 | 另需 |
|---|---|---|
| macOS | `.dmg`，内含已签名的应用 | 签名证书(可用 `FLUXMAIL_SIGN` 指定)；没有证书时使用 ad hoc 签名，只能在本机打开 |
| Windows | `FluxMail-setup.exe`，按用户安装，无需管理员权限 | [Inno Setup 6](https://jrsoftware.org/isinfo.php):`winget install JRSoftware.InnoSetup` |
| Debian、Ubuntu / Fedora、openSUSE | `.deb` / `.rpm` | |
| Arch | `.pkg.tar.zst` | `base-devel` |

没有 Task 时运行 `bun scripts/package.ts`。移动端用 `nsh package --target ios` 或 `android` 打包。

应用自始至终由 Rust 与原生代码构成:`cargo run`、`nsh run` 与 `nsh package` 挂载根组件时不启动 JavaScript VM。

## 架构

UI 从不直接与邮件服务器通信。它只说一套小巧、与传输无关的协议，由引擎应答。

```mermaid
flowchart LR
    UI["UI 页面<br/>src/pages"] --> Store["Store<br/>src/store"]
    Store -->|"Query / Command"| Backend{{"Backend"}}
    Backend -->|"事件流"| Store
    Backend --> Local["LocalBackend<br/>进程内引擎"]
    Backend -.-> Remote["远程后端<br/>WebSocket(计划中)"]
    Local --> Engine["fluxmail-engine"]
    Engine --> Storage[("SQLite")]
    Engine --> Keychain["系统钥匙串"]
    Engine --> Drivers["IMAP · POP3 · JMAP<br/>Gmail · Graph · SMTP"]
```

- **`fluxmail-proto`** 定义所有 `Query`、`Command` 与 `Event`。它可编译到 `wasm32`,Web 或云端宿主可原样复用。
- **`fluxmail-engine`** 为每个账户运行一个 worker,按序应用事件，只依赖 trait:存储、凭据、连接器与文件。
- **事件是写入 UI 状态的唯一路径。** 命令从不乐观更新列表。

<details>
<summary><b>工作区 crate</b></summary>
<br>

| Crate | 职责 |
|---|---|
| `fluxmail-proto` | 所有客户端与宿主共享的 ID、值类型、查询、命令与事件 |
| `fluxmail-engine` | 账户 worker、同步、发件箱、MIME、规则、垃圾邮件过滤、通讯录、导出与备份 |
| `fluxmail-store-sqlite` | 基于 SeaORM 的本地数据库，迁移只增不改 |
| `fluxmail-imap` · `fluxmail-pop3` | 自行实现的 IMAP 与 POP3 客户端 |
| `fluxmail-jmap` · `fluxmail-gmail` · `fluxmail-graph` | HTTPS 邮件 API,含原生发信与通讯录 |
| `fluxmail-smtp` · `fluxmail-sieve` | SMTP 发信与 ManageSieve 规则 |
| `fluxmail-carddav` · `fluxmail-ldap` | CardDAV 通讯录与 LDAP 目录 |
| `fluxmail-oauth` | PKCE 登录、回环重定向、设备码与令牌刷新 |
| `fluxmail-crypto` | OpenPGP、S/MIME 与 Autocrypt |
| `fluxmail-mailauth` | DKIM、SPF、DMARC、ARC 与 BIMI |
| `fluxmail-autoconfig` | 服务商预设、autoconfig、ISPDB、JMAP 探测、DNS SRV/MX 与 Autodiscover |
| `fluxmail-net` | 基于 TCP 与 rustls 的传输层，含超时与取消 |
| `fluxmail-translate` | 邮件翻译服务 |
| `fluxmail-host` | 用本机原生服务组装引擎，供应用与 MCP 服务共用 |
| `fluxmail-mcp` | MCP 服务，独立的程序 |

</details>

完整架构见 [`AGENTS.md`](AGENTS.md),设计系统见 [`DESIGN.md`](DESIGN.md)。

## 配置

密码账户无需配置。OAuth 登录需为每个服务商注册应用，注册信息不进入版本库。

```sh
export FLUXMAIL_OAUTH_CLIENTS='{
  "google":    { "client_id": "…", "client_secret": "…" },
  "microsoft": { "client_id": "…" },
  "yahoo":     { "client_id": "…", "client_secret": "…" }
}'
```

缺少某项只会禁用该服务商的登录。

FluxMail 账号、配置同步与匿名统计需要 FluxMail 服务。调试构建默认连接 `https://cloud.fluxmail.cn`，且不向它上报统计；构建时设 `FLUXMAIL_CLOUD_URL=http://127.0.0.1:8090` 则改连本机服务。发布构建只在打包时设置了 `FLUXMAIL_CLOUD_URL` 才包含这些功能，例如 `FLUXMAIL_CLOUD_URL=https://… task package`，发布流程从同名的仓库变量读取。Google 与 Microsoft 账户都经该服务登录，有没有 FluxMail 账号都一样，用的是服务自己的网页应用注册；上面的注册信息用于其他服务商，以及服务不可用时的 Google 与 Microsoft 登录。

<details>
<summary><b>注册信息来源</b></summary>
<br>

取找到的第一个来源，多个来源不会合并。

1. 运行时的 `FLUXMAIL_OAUTH_CLIENTS`。
2. 编译时的 `FLUXMAIL_OAUTH_CLIENTS`,嵌入发布构建。
3. 仓库根目录的 `oauth.local.json`(仅 debug 构建，已被 git 忽略)。

每项都需要 `client_id`。Google 与 Yahoo 还需要 `client_secret`;Microsoft 可选填 `tenant`。

</details>

<details>
<summary><b>重定向</b></summary>
<br>

登录默认监听一个空闲的回环端口。每项也可改为设置以下**其一**:

- `loopback_port`:固定端口，用于要求重定向地址精确匹配的服务商。
- `redirect_uri`:私有 scheme 或 `https` 地址，由宿主应用接收后传给 `CompleteAuthorization`。

</details>

<details>
<summary><b>服务商设置</b></summary>
<br>

- **Google**:在 OAuth 客户端所属的 Cloud 项目中启用 [Gmail API](https://console.cloud.google.com/apis/library/gmail.googleapis.com),如需通讯录再启用 [People API](https://console.cloud.google.com/apis/library/people.googleapis.com)。使用邮箱的主地址登录。没有注册信息时，可在 Google 表单中改用[应用专用密码](https://myaccount.google.com/apppasswords),邮件经 IMAP 和 SMTP 收发。
- **Microsoft**:授予委托权限 `Contacts.ReadWrite`,共享邮箱另需 `Contacts.ReadWrite.Shared`。
- 在申请通讯录权限之前登录的账户，邮件不受影响;重新登录即可启用通讯录。

</details>

## MCP 服务

`fluxmail-mcp` 让 AI 代理通过 [Model Context Protocol](https://modelcontextprotocol.io) 读取、搜索和发送邮件。它使用同一个引擎，但是独立的程序：无需运行客户端，账户、数据库与钥匙串条目也都是自己的。

```sh
cargo build --release -p fluxmail-mcp
```

在 MCP 客户端中注册:

```json
{
  "mcpServers": {
    "fluxmail": {
      "command": "/path/to/fluxmail-mcp",
      "args": ["serve", "--files-dir", "/path/to/shared/files"]
    }
  }
}
```

然后让 AI 配置邮箱，例如"帮我添加邮箱 you@example.com"。服务器会自动查找，浏览器会打开一个登录页面。密码从该页面直接交给邮箱服务商并存入系统钥匙串，AI 看不到。

| 邮箱 | 页面需要什么 |
|---|---|
| QQ、163、126、iCloud | 授权码或应用专用密码，页面会提示在哪里获取 |
| Gmail、Outlook、Yahoo | 服务商自己的登录页，需要 [OAuth 注册信息](#配置) |
| 没有注册信息的 Gmail | 应用专用密码，告诉 AI 使用它即可 |
| 其他邮箱 | 密码;找不到服务器时，把 IMAP 或 POP3 以及 SMTP 服务器告诉 AI |

在终端里用 `fluxmail-mcp account add` 也可以完成同样的配置，见 `fluxmail-mcp account --help`。

| 工具 | |
|---|---|
| 账户 | `add_account` `sign_in_account` `remove_account` |
| 读取 | `list_accounts` `list_mailboxes` `list_messages` `search_messages` `read_message` `read_thread` `get_attachment` `sync_mail` `list_outbox` |
| 发送 | `send_message` `cancel_outgoing` |

- `--read-only` 不提供发送类工具和 `remove_account`。
- `--files-dir` 是附件唯一可读取和保存的目录;不设置则不接触任何本地文件。
- 所有会话共用一个持有引擎的后台进程。最后一次请求十分钟后，且没有待发邮件时，它会自行退出。

> [!WARNING]
> 邮件内容由陌生人书写，可能试图指使代理。请在 MCP 客户端中保留对 `send_message` 的确认，或使用 `--read-only`。

## 扩展界面

Rust 根不带 JS VM。动态版本 `App.tsx` 从 TSX 挂载同样的原生模块，并在同一引擎之上加入可热替换的扩展。

```tsx
import { mount, Text } from "nsh";
import { App, ExtensionSlot, WorkspacePlace } from "fluxmail/native";

mount(() => (
  <App>
    <ExtensionSlot slot="titlebarEnd" id="acme.status" render={() => <Text>Synced</Text>} />
    <WorkspacePlace id="acme.automations" label="Automations" render={() => <Text>Rules</Text>} />
  </App>
));
```

- **模块**:用 `MailListModule`、`MailReaderModule`、`ComposeModule` 等部件组合应用。
- **插槽与表面**:用 `ExtensionSlot` 注入命名插槽，用 `SurfaceOverride` 整面替换。
- **隔离**:每个扩展各自捕获错误，并在卸载或热重载时自行清理。

运行 `nsh dev App.tsx` 获得约 120 ms 的热重载。`nsh check` 会重新生成 `.nsh/types/fluxmail/native.d.ts` 中的类型声明。

<details>
<summary><b>发布签名的 UI 更新</b></summary>
<br>

更新默认关闭。打包 `App.tsx` 之前，在 `nsh.json` 中设置 `updater.url`、`updater.publicKey` 与 `updater.packages.roots`,并用 `nsh certify` 为应用 `id` 认证发布密钥。根密钥须离线保存。

```sh
# 构建号必须大于已安装应用及此前所有包。
nsh publish App.tsx --build 2 --key release.secret --cert release.cert -o ui-2.nshpkg
nsh verify ui-2.nshpkg --root root.pub
nsh update-manifest --entry App.tsx --package ui-2.nshpkg --key manifest.secret
```

包、清单与签名须一同发布。应用会暂存验证通过的包供下次启动使用，失败时回退到上一个正常的 UI。新的原生 API 仍需发布新的二进制。

> [!WARNING]
> 包可以调用原生邮件桥。只发布第一方版本：模块边界不是沙箱。

</details>

## 开发

```sh
cargo lint      # 对所有 crate 与 target 运行 clippy,警告视为错误
cargo nt        # 经 cargo-nextest 运行全部测试
nsh check       # cargo check,再对 TSX 做类型检查
nsh test        # cargo test,再跑 headless *.test.tsx 测试
cargo fmt
```

> [!TIP]
> 推荐使用 NSH 开发所用的 Cargo 分支 [huacnlee/cargo](https://github.com/huacnlee/cargo) 构建。它在各项目与工作树间只构建一次依赖，并将缓存控制在大小上限内。
>
> ```sh
> curl -fsSL https://huacnlee.github.io/cargo/install.sh | sh
> ```

贡献者提交改动前，请先阅读 [`AGENTS.md`](AGENTS.md) 了解约定、lint 规则与测试布局。

## 开源协议

FluxMail 采用 [GNU Affero 通用公共许可证 v3.0](LICENSE)（`AGPL-3.0-only`）。分发修改版，或通过网络向他人提供修改版服务时，必须以相同协议向其提供源代码。
